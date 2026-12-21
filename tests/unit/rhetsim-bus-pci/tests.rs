use rhetsim_bus_pci::{PciConfig, PciFunction, PciHostConfig, PciHostUnit};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};

const DEV_BAR: u64 = 0x4000_0000;
const BAR_SIZE: u64 = 0x1000;

struct TestFunction {
    bdf: (u8, u8, u8),
    config: PciConfig,
    value: u32,
}

impl TestFunction {
    fn new(bdf: (u8, u8, u8), vendor: u16, device: u16) -> Self {
        Self {
            bdf,
            config: PciConfig::new(vendor, device, 0, 0x030000, BAR_SIZE as u32),
            value: 0,
        }
    }
}

impl PciFunction for TestFunction {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.config.read(offset, size)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        self.config.write(offset, size, value);
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        Some((DEV_BAR, BAR_SIZE))
    }

    fn mmio_read(&mut self, _offset: u64, data: &mut [u8]) -> bool {
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (self.value >> (8 * index.min(3))) as u8;
        }
        true
    }

    fn mmio_write(&mut self, _offset: u64, data: &[u8]) -> bool {
        let mut value = 0u32;
        for (index, byte) in data.iter().enumerate().take(4) {
            value |= (*byte as u32) << (8 * index);
        }
        self.value = value;
        true
    }
}

fn host_with_endpoint() -> PciHostUnit {
    let config = PciHostConfig {
        ecam_base: 0x3000_0000,
        ecam_size: 0x0100_0000,
        mmio_base: DEV_BAR,
        mmio_size: BAR_SIZE,
        ..PciHostConfig::default()
    };
    let unit = PciHostUnit::new("pci0", &config);
    let host = unit.host();
    let mut host = host.lock().expect("pci host lock");
    let bdf = host.next_bdf().expect("root port");
    host.add_device(Box::new(TestFunction::new(bdf, 0x1234, 0x5678)))
        .expect("attach endpoint");
    unit
}

#[test]
fn ecam_config_reads_and_writes_attached_endpoint() {
    let unit = host_with_endpoint();
    let ecam = &unit;
    // Bus 1, device 0, function 0 starts at ECAM offset 0x10_0000.
    let vendor = ecam.read(0x10_0000, MemAccessSize::U16).expect("vendor");
    assert_eq!(vendor, 0x1234);
    let device = ecam.read(0x10_0002, MemAccessSize::U16).expect("device");
    assert_eq!(device, 0x5678);
    let id = ecam.read(0x10_0000, MemAccessSize::U32).expect("id");
    assert_eq!(id & 0xFFFF, 0x1234);
    assert_eq!(id >> 16, 0x5678);

    ecam.write(0x10_0004, MemAccessSize::U16, 0x0006)
        .expect("command write");
    let command = ecam.read(0x10_0004, MemAccessSize::U16).expect("command");
    assert_eq!(command, 0x0006);

    // Vendor ID remains read-only.
    ecam.write(0x10_0000, MemAccessSize::U16, 0xFFFF)
        .expect("vendor write ignored");
    let vendor = ecam.read(0x10_0000, MemAccessSize::U16).expect("vendor");
    assert_eq!(vendor, 0x1234);
}

#[test]
fn absent_function_reads_all_ones() {
    let unit = host_with_endpoint();
    let absent = unit.read(0x20_0000, MemAccessSize::U32).expect("absent");
    assert_eq!(absent, 0xFFFF_FFFF);
    let absent16 = unit.read(0x20_0000, MemAccessSize::U16).expect("absent");
    assert_eq!(absent16, 0xFFFF);
}

#[test]
fn mmio_window_routes_to_endpoint_bar() {
    let unit = host_with_endpoint();
    unit.write(0x10_0004, MemAccessSize::U16, 0x0002)
        .expect("enable memory decode");
    let mmio_offset = DEV_BAR - unit.base();
    unit.write(mmio_offset, MemAccessSize::U32, 0x1234_5678)
        .expect("bar write");
    let readback = unit
        .read(mmio_offset, MemAccessSize::U32)
        .expect("bar read");
    assert_eq!(readback, 0x1234_5678);
    // Reads outside both windows are rejected.
    assert!(unit.read(0x8000_0000, MemAccessSize::U32).is_err());
}

#[test]
fn hidden_slot_mmio_reads_zero_and_ignores_writes() {
    let config = PciHostConfig {
        ecam_base: 0x3000_0000,
        ecam_size: 0x0100_0000,
        mmio_base: DEV_BAR,
        mmio_size: BAR_SIZE,
        ..PciHostConfig::default()
    };
    let unit = PciHostUnit::new("pci0", &config);
    let bdf = (1, 0, 0);
    {
        let host = unit.host();
        let mut host = host.lock().expect("pci host lock");
        host.declare_slot(bdf, Some((DEV_BAR, BAR_SIZE)), true)
            .expect("declare slot");
        host.bind_slot_function(bdf, Box::new(TestFunction::new(bdf, 0x1234, 0x5678)))
            .expect("bind function");
    }
    let mmio_offset = DEV_BAR - unit.base();
    // Absent/powered-off slot accesses complete with zero reads and ignored
    // writes instead of aborting the guest (for example during driver remove).
    unit.write(mmio_offset, MemAccessSize::U32, 0x1234_5678)
        .expect("hidden write ignored");
    assert_eq!(
        unit.read(mmio_offset, MemAccessSize::U32)
            .expect("hidden read"),
        0
    );
    {
        let host = unit.host();
        let mut host = host.lock().expect("pci host lock");
        host.set_slot_presence(bdf, true).expect("presence");
        host.set_slot_power(bdf, true).expect("power on");
    }
    unit.write(0x10_0004, MemAccessSize::U16, 0x0002)
        .expect("enable memory decode");
    unit.write(mmio_offset, MemAccessSize::U32, 0x1234_5678)
        .expect("visible write");
    assert_eq!(
        unit.read(mmio_offset, MemAccessSize::U32)
            .expect("visible read"),
        0x1234_5678
    );
}
