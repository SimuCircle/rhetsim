//! End-to-end: CPU enumerates PCIe devices via ECAM and accesses BAR memory.
//!
//! Memory map (all addresses < 0x80000000 to avoid RV64 LUI sign-extension):
//!   0x0000_0000 — DRAM (64 KiB, CPU code + results)
//!   0x3000_0000 — PCIe ECAM config space (RC as MemTarget)
//!   0x4000_0000 — PCIe device 0 BAR0 (4 KiB)
//!   0x5000_0000 — PCIe device 1 BAR0 (4 KiB)
//!
//! The CPU:
//!   1. Reads device 0 vendor/device ID via ECAM
//!   2. Reads device 1 vendor/device ID via ECAM
//!   3. Writes 0x1234_5678 to device 0 BAR0
//!   4. Writes 0xABCD_EF01 to device 1 BAR0
//!   5. Reads back both values and stores to DRAM results area
//!   6. ECALL to halt

use rhetsim_bus_pci::{PciConfig, PciFunction, PciHostConfig, PciHostUnit};
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_cpu_riscv::RiscvCpu;
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

const DRAM_BASE: u64 = 0x0000_0000;
const DRAM_SIZE: usize = 64 * 1024;
const DEV0_BAR: u64 = 0x4000_0000;
const DEV1_BAR: u64 = 0x5000_0000;
const BAR_SIZE: usize = 4096;
const RESULT_OFFSET: u64 = 0x2000;

struct TestEndpoint {
    bdf: (u8, u8, u8),
    config: PciConfig,
    bar: (u64, u64),
    mem: Arc<Dram>,
}

impl TestEndpoint {
    fn new(
        bdf: (u8, u8, u8),
        vendor: u16,
        device: u16,
        class_code: u32,
        bar: (u64, u64),
        mem: Arc<Dram>,
    ) -> Self {
        Self {
            bdf,
            config: PciConfig::new(vendor, device, 0, class_code, bar.1 as u32),
            bar,
            mem,
        }
    }
}

fn access_size(len: usize) -> Option<MemAccessSize> {
    match len {
        1 => Some(MemAccessSize::U8),
        2 => Some(MemAccessSize::U16),
        4 => Some(MemAccessSize::U32),
        8 => Some(MemAccessSize::U64),
        _ => None,
    }
}

impl PciFunction for TestEndpoint {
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
        Some(self.bar)
    }

    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool {
        let Some(size) = access_size(data.len()) else {
            return false;
        };
        let Ok(value) = self.mem.read(offset, size) else {
            return false;
        };
        let bytes = value.to_le_bytes();
        data.copy_from_slice(&bytes[..data.len()]);
        true
    }

    fn mmio_write(&mut self, offset: u64, data: &[u8]) -> bool {
        let Some(size) = access_size(data.len()) else {
            return false;
        };
        let mut bytes = [0u8; 8];
        bytes[..data.len()].copy_from_slice(data);
        self.mem
            .write(offset, size, u64::from_le_bytes(bytes))
            .is_ok()
    }
}

#[test]
fn cpu_enumerates_and_accesses_pcie_devices() {
    // --- Build PCIe topology ---
    let dev0_mem = Arc::new(Dram::with_base("dev0-bar0", BAR_SIZE, 0));
    let dev1_mem = Arc::new(Dram::with_base("dev1-bar0", BAR_SIZE, 0));

    let host_unit = PciHostUnit::new("pcie0", &PciHostConfig::default());
    {
        let host = host_unit.host();
        let mut host = host.lock().expect("pci host lock");
        let bdf0 = host.next_bdf().expect("root port 0");
        host.add_device(Box::new(TestEndpoint::new(
            bdf0,
            0x10DE,
            0x2204,
            0x030200,
            (DEV0_BAR, BAR_SIZE as u64),
            Arc::clone(&dev0_mem),
        )))
        .expect("attach device 0");
        let bdf1 = host.next_bdf().expect("root port 1");
        assert_ne!(bdf0, bdf1);
        host.add_device(Box::new(TestEndpoint::new(
            bdf1,
            0x1234,
            0x5678,
            0x020000,
            (DEV1_BAR, BAR_SIZE as u64),
            Arc::clone(&dev1_mem),
        )))
        .expect("attach device 1");
    }

    // --- Build MemBus ---
    let mut bus = MemBus::new("system-bus");
    let dram = Arc::new(Dram::with_base("dram0", DRAM_SIZE, DRAM_BASE));
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        DRAM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let pci_base = host_unit.base();
    let pci = Arc::new(host_unit);
    bus.map(
        pci.clone() as Arc<dyn MemTarget>,
        pci_base,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    // --- Build RV64I program ---
    // x3 = DEV0 BAR     (0x40000000)
    // x4 = DEV1 BAR     (0x50000000)
    // x10 = results     (0x00002000)
    // x1, x5 = temps
    let prog: Vec<u32> = vec![
        // Setup base addresses (all bit 31 = 0, safe for RV64 LUI)
        0x400001B7, // LUI  x3,  0x40000       ; x3  = 0x40000000 (DEV0 BAR)
        0x50000237, // LUI  x4,  0x50000       ; x4  = 0x50000000 (DEV1 BAR)
        0x00002537, // LUI  x10, 0x2           ; x10 = 0x00002000 (results)
        // --- Read device 0 config: bus 1 dev 0 fn 0 → ECAM 0x30100000 ---
        0x301000B7, // LUI  x1, 0x30100        ; x1 = 0x30100000 (ECAM + 0x100000)
        0x0000A283, // LW   x5, 0(x1)          ; x5 = vendor|device ID
        0x00552023, // SW   x5, 0(x10)         ; results[0] = dev0 ID
        0x00200313, // ADDI x6, x0, 2          ; x6 = COMMAND.MEMORY_ENABLE
        0x0060A223, // SW   x6, 4(x1)          ; enable memory decode on dev0
        // --- Read device 1 config: bus 2 dev 0 fn 0 → ECAM 0x30200000 ---
        0x302000B7, // LUI  x1, 0x30200        ; x1 = 0x30000000 + 0x200000
        0x0000A283, // LW   x5, 0(x1)          ; x5 = vendor|device ID
        0x00552223, // SW   x5, 4(x10)         ; results[4] = dev1 ID
        0x00200313, // ADDI x6, x0, 2          ; x6 = COMMAND.MEMORY_ENABLE
        0x0060A223, // SW   x6, 4(x1)          ; enable memory decode on dev1
        // --- Write 0x12345678 to device 0 BAR0 ---
        // LUI x1, 0x12345 → x1 = 0x12345000
        // ADDI x1, x1, 0x678 → x1 = 0x12345678
        0x123450B7, // LUI  x1, 0x12345
        0x67808093, // ADDI x1, x1, 0x678
        0x0011A023, // SW   x1, 0(x3)          ; dev0_bar[0] = 0x12345678
        // --- Write 0x0A0B0C0D to device 1 BAR0 ---
        // LUI x1, 0x0A0B1 → x1 = 0x0A0B1000
        // ADDI x1, x1, -0xFF3 → but that's tricky...
        // Simpler: use two smaller values
        // Actually, 0x0A0B0C0D:
        // LUI x1, 0x0A0B1 → 0x0A0B1000
        // ADDI x1, x1, -0xFF3... no.
        // 0x0A0B0C0D = 0x0A0B1000 + (-0x3F3)
        // -0x3F3 = 0xFFFF_FC0D? No.
        // 0x0A0B1000 - 0x0A0B0C0D = 0x3F3. So 0x0A0B0C0D = 0x0A0B1000 - 0x3F3 is wrong.
        // Let me just pick a simpler constant: 0x0ABC_0DEF
        // 0x0ABC0DEF = 0x0ABC1000 + (-0x211)? 0x0ABC1000 - 0x211 = 0x0ABC0DEF. Yes!
        // -0x211 as 12-bit signed: 0xDEF. Check: 0xDEF = 3567, as signed 12-bit = 3567-4096=-529? No.
        // Let me just use 0x0ABCDEF0 instead.
        // 0x0ABCDEF0: LUI 0x0ABCE → 0x0ABCE000, ADDI -0x110 → 0x0ABCE000 - 0x110 = 0x0ABCDEF0?
        // 0x0ABCE000 - 0x110 = 0x0ABCDEF0. Wait, E000 - 110 = DEF0? yes!
        // -0x110 as 12-bit = 0xEF0. Check: 0xEF0 = 3824, signed = 3824-4096=-272. So -272 = -0x110. Hmm, -0x110 = -272. ✓
        // So ADDI x1, x1, 0xEF0 (which is sign-extended to -272 = -0x110)
        // But actually in the instruction encoding, the immediate is the raw 12-bit value.
        // 0xEF0 as 12 bits = 0xEF0. As signed: bit 11 = 1, so negative = -(0x1000-0xEF0) = -0x110 = -272
        // 0x0ABCE000 + (-272) = 0x0ABCE000 - 0x110 = 0x0ABCDEF0 ✓
        0x0ABCE0B7, // LUI  x1, 0x0ABCE
        0xEF008093, // ADDI x1, x1, -272       ; x1 = 0x0ABCDEF0
        0x00122023, // SW   x1, 0(x4)          ; dev1_bar[0] = 0x0ABCDEF0
        // --- Read back from BARs ---
        0x0001A283, // LW   x5, 0(x3)          ; readback dev0
        0x00552423, // SW   x5, 8(x10)         ; results[8]
        0x00022283, // LW   x5, 0(x4)          ; readback dev1
        0x00552623, // SW   x5, 12(x10)        ; results[12]
        // ECALL (halt)
        0x00000073,
    ];

    let binary: Vec<u8> = prog.iter().flat_map(|w| w.to_le_bytes()).collect();

    // --- Create CPU and run ---
    let mut cpu = RiscvCpu::with_bus("rv-core0", Arc::clone(&bus), DRAM_BASE);
    cpu.load_binary(&binary, 0).expect("load binary");

    use rhetsim_core::backend::execution::ExecutionBackend;
    let consumed = cpu.exec(1000).expect("CPU exec");
    assert!(cpu.is_halted(), "CPU should halt after ECALL");
    assert_eq!(consumed, prog.len() as u64);

    // --- Verify results in DRAM ---
    // Result[0]: device 0 vendor|device = 0x2204_10DE
    let id0 = dram.read(RESULT_OFFSET, MemAccessSize::U32).unwrap();
    assert_eq!(id0 & 0xFFFF, 0x10DE, "device 0 vendor_id mismatch");
    assert_eq!((id0 >> 16) & 0xFFFF, 0x2204, "device 0 device_id mismatch");

    // Result[4]: device 1 vendor|device = 0x5678_1234
    let id1 = dram.read(RESULT_OFFSET + 4, MemAccessSize::U32).unwrap();
    assert_eq!(id1 & 0xFFFF, 0x1234, "device 1 vendor_id mismatch");
    assert_eq!((id1 >> 16) & 0xFFFF, 0x5678, "device 1 device_id mismatch");

    // Result[8]: readback from device 0 BAR0 = 0x12345678
    let rb0 = dram.read(RESULT_OFFSET + 8, MemAccessSize::U32).unwrap();
    assert_eq!(rb0, 0x1234_5678, "device 0 BAR readback mismatch");

    // Result[12]: readback from device 1 BAR0 = 0x0ABCDEF0
    let rb1 = dram.read(RESULT_OFFSET + 12, MemAccessSize::U32).unwrap();
    assert_eq!(rb1, 0x0ABC_DEF0, "device 1 BAR readback mismatch");

    // Verify BAR memory directly
    assert_eq!(dev0_mem.read(0, MemAccessSize::U32).unwrap(), 0x1234_5678);
    assert_eq!(dev1_mem.read(0, MemAccessSize::U32).unwrap(), 0x0ABC_DEF0);
}
