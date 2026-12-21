//! ARM SoC integration test — full platform with six peripherals
//!
//! Memory map:
//!   0x0000_0000 — DRAM (128 KiB, code + data + results)
//!   0x0800_0000 — GICv3 (Distributor + Redistributor)
//!   0x0900_0000 — UART0 (16550)
//!   0x0A00_0000 — DMA engine
//!   0x0B00_0000 — VirtIO console
//!   0x1000_0000 — PCIe ECAM config space
//!   0x2000_0000 — PCIe device BAR0 (4 KiB NIC)
//!
//! The ARM CPU:
//!   1. Writes "SoC\n" to UART
//!   2. Writes test pattern to DRAM, programs DMA to copy it
//!   3. Verifies DMA status and reads back copied data
//!   4. Reads VirtIO console magic register
//!   5. Writes "OK" to VirtIO console TX port
//!   6. Enumerates PCIe device via ECAM, reads vendor/device ID
//!   7. Writes 0xCAFEBABE to PCIe BAR0, reads back
//!   8. Stores all results to DRAM, parks in WFI

use rhetsim_bus_pci::{PciConfig, PciFunction, PciHostConfig, PciHostUnit};
use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_cpu_arm::cpu::ArmCpu;
use rhetsim_intc_gicv3::Gicv3;
use rhetsim_io_dma::DmaEngine;
use rhetsim_io_uart::Uart;
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

const DRAM_BASE: u64 = 0x0000_0000;
const DRAM_SIZE: usize = 128 * 1024;
const GIC_BASE: u64 = 0x0800_0000;
const UART_BASE: u64 = 0x0900_0000;
const DMA_BASE: u64 = 0x0A00_0000;
const VIRTIO_BASE: u64 = 0x0B00_0000;
const ECAM_BASE: u64 = 0x1000_0000;
const PCIE_BAR: u64 = 0x2000_0000;
const BAR_SIZE: usize = 4096;

const SRC_OFF: u64 = 0x4000;
const DST_OFF: u64 = 0x5000;
const RESULT_OFF: u64 = 0x1_0000;

// ── AArch64 instruction encoding helpers ──────────────────────

fn movz(rd: u32, imm16: u32, shift: u32) -> u32 {
    let hw = shift / 16;
    0xD2800000 | (hw << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn movk(rd: u32, imm16: u32, shift: u32) -> u32 {
    let hw = shift / 16;
    0xF2800000 | (hw << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn strb_uoff(rt: u32, rn: u32, offset: u32) -> u32 {
    0x39000000 | ((offset & 0xFFF) << 10) | (rn << 5) | rt
}

fn str_w_uoff(rt: u32, rn: u32, byte_offset: u32) -> u32 {
    0xB9000000 | (((byte_offset / 4) & 0xFFF) << 10) | (rn << 5) | rt
}

fn ldr_w_uoff(rt: u32, rn: u32, byte_offset: u32) -> u32 {
    0xB9400000 | (((byte_offset / 4) & 0xFFF) << 10) | (rn << 5) | rt
}

fn str_x_uoff(rt: u32, rn: u32, byte_offset: u32) -> u32 {
    0xF9000000 | (((byte_offset / 8) & 0xFFF) << 10) | (rn << 5) | rt
}

fn wfi() -> u32 {
    0xD503_207F
}

struct NicEndpoint {
    bdf: (u8, u8, u8),
    config: PciConfig,
    mem: Arc<Dram>,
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

impl PciFunction for NicEndpoint {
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
        Some((PCIE_BAR, BAR_SIZE as u64))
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
fn arm_soc_full_platform() {
    // ── Build peripherals ─────────────────────────────────────
    let dram = Arc::new(Dram::with_base("dram0", DRAM_SIZE, DRAM_BASE));
    let gic = Arc::new(Gicv3::new("gic0", 1, 64, GIC_BASE));
    let uart = Arc::new(Uart::new("uart0"));
    let virtio = Arc::new(MmioConsole::new("vcon0", VIRTIO_BASE));

    let nic_mem = Arc::new(Dram::with_base("nic-bar0", BAR_SIZE, 0));
    let pcie = PciHostUnit::new(
        "pcie0",
        &PciHostConfig {
            ecam_base: ECAM_BASE,
            ecam_size: 0x0100_0000,
            mmio_base: PCIE_BAR,
            mmio_size: BAR_SIZE as u64,
            ..PciHostConfig::default()
        },
    );
    {
        let host = pcie.host();
        let mut host = host.lock().expect("pci host lock");
        let bdf = host.next_bdf().expect("root port");
        host.add_device(Box::new(NicEndpoint {
            bdf,
            config: PciConfig::new(0x8086, 0x15B8, 0, 0x020000, BAR_SIZE as u32),
            mem: Arc::clone(&nic_mem),
        }))
        .expect("attach NIC endpoint");
    }
    let pcie_base = pcie.base();
    let pcie = Arc::new(pcie);

    // ── Build MemBus ──────────────────────────────────────────
    let mut bus = MemBus::new("sys-bus");
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        DRAM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        gic.clone() as Arc<dyn MemTarget>,
        GIC_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        uart.clone() as Arc<dyn MemTarget>,
        UART_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        virtio.clone() as Arc<dyn MemTarget>,
        VIRTIO_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        pcie.clone() as Arc<dyn MemTarget>,
        pcie_base,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    // DMA needs bus access
    let dma = Arc::new(DmaEngine::new("dma0", DMA_BASE, bus.clone()));
    // Re-open bus to add DMA (need mutable access — rebuild)
    let mut bus2 = MemBus::new("sys-bus");
    bus2.map(
        dram.clone() as Arc<dyn MemTarget>,
        DRAM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus2.map(
        gic.clone() as Arc<dyn MemTarget>,
        GIC_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus2.map(
        uart.clone() as Arc<dyn MemTarget>,
        UART_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus2.map(
        dma.clone() as Arc<dyn MemTarget>,
        DMA_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus2.map(
        virtio.clone() as Arc<dyn MemTarget>,
        VIRTIO_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus2.map(
        pcie.clone() as Arc<dyn MemTarget>,
        pcie_base,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus2 = Arc::new(bus2);

    // ── Build ARM CPU ─────────────────────────────────────────
    let mut cpu = ArmCpu::with_bus("arm-core0", bus2.clone(), DRAM_BASE);
    cpu.wire_irq_services(0, &*gic, gic.clone());
    cpu.set_sp(DRAM_BASE + DRAM_SIZE as u64);

    // Register assignments:
    //   X2  = UART base     (0x0900_0000)
    //   X3  = DMA base      (0x0A00_0000)
    //   X4  = ECAM base     (0x1000_0000)
    //   X5  = PCIe BAR base (0x2000_0000)
    //   X6  = results area  (0x0001_0000)
    //   X7  = VirtIO base   (0x0B00_0000)
    //   X8  = scratch addr
    //   X0, X1, X9 = temps
    let prog: Vec<u32> = vec![
        // ── Set up base addresses ─────────────────────────────
        movz(2, 0x0000, 0),
        movk(2, 0x0900, 16), // X2 = UART
        movz(3, 0x0000, 0),
        movk(3, 0x0A00, 16), // X3 = DMA
        movz(4, 0x0000, 0),
        movk(4, 0x1010, 16), // X4 = ECAM bus 1 (ECAM + 0x10_0000)
        movz(5, 0x0000, 0),
        movk(5, 0x2000, 16), // X5 = PCIe BAR
        movz(6, 0x0000, 0),
        movk(6, 0x0001, 16), // X6 = results
        movz(7, 0x0000, 0),
        movk(7, 0x0B00, 16), // X7 = VirtIO
        // ── Part 1: Write "SoC\n" to UART ─────────────────────
        movz(0, b'S' as u32, 0),
        strb_uoff(0, 2, 0),
        movz(0, b'o' as u32, 0),
        strb_uoff(0, 2, 0),
        movz(0, b'C' as u32, 0),
        strb_uoff(0, 2, 0),
        movz(0, b'\n' as u32, 0),
        strb_uoff(0, 2, 0),
        // ── Part 2: Write test pattern to DRAM at SRC_OFF ─────
        movz(8, SRC_OFF as u32, 0), // X8 = 0x4000
        movz(0, 0xBEEF, 0),
        movk(0, 0xDEAD, 16), // X0 = 0xDEADBEEF
        str_w_uoff(0, 8, 0), // DRAM[0x4000] = 0xDEADBEEF
        movz(0, 0xFACE, 0),
        movk(0, 0xCAFE, 16), // X0 = 0xCAFEFACE
        str_w_uoff(0, 8, 4), // DRAM[0x4004] = 0xCAFEFACE
        // ── Part 3: Program DMA transfer ──────────────────────
        // SRC_ADDR (offset 0x00) = 0x4000
        movz(0, SRC_OFF as u32, 0),
        str_x_uoff(0, 3, 0), // DMA[0x00] = src
        // DST_ADDR (offset 0x08) = 0x5000
        movz(0, DST_OFF as u32, 0),
        str_x_uoff(0, 3, 8), // DMA[0x08] = dst
        // LENGTH (offset 0x10) = 8 bytes
        movz(0, 8, 0),
        str_w_uoff(0, 3, 0x10), // DMA[0x10] = 8
        // CTRL = 1 (start)
        movz(0, 1, 0),
        str_w_uoff(0, 3, 0x14), // DMA[0x14] = start
        // ── Part 4: Read DMA status → results[0] ─────────────
        ldr_w_uoff(0, 3, 0x18), // X0 = DMA STATUS
        str_w_uoff(0, 6, 0),    // results[0]
        // ── Part 5: Verify DMA copy ──────────────────────────
        movz(8, DST_OFF as u32, 0), // X8 = 0x5000
        ldr_w_uoff(0, 8, 0),
        str_w_uoff(0, 6, 4), // results[4] = DRAM[0x5000]
        ldr_w_uoff(0, 8, 4),
        str_w_uoff(0, 6, 8), // results[8] = DRAM[0x5004]
        // ── Part 6: VirtIO magic → results[12] ───────────────
        ldr_w_uoff(0, 7, 0),  // VirtIO magic
        str_w_uoff(0, 6, 12), // results[12]
        // ── Part 7: Write "OK" to VirtIO TX ──────────────────
        movz(0, b'O' as u32, 0),
        str_w_uoff(0, 7, 0x100), // VirtIO TX port
        movz(0, b'K' as u32, 0),
        str_w_uoff(0, 7, 0x100),
        // ── Part 8: PCIe ECAM read → results[16] ─────────────
        ldr_w_uoff(0, 4, 0),  // ECAM[0] = vendor|device
        str_w_uoff(0, 6, 16), // results[16]
        // ── Part 9: Write 0xCAFEBABE to PCIe BAR, readback ───
        movz(0, 2, 0),
        str_w_uoff(0, 4, 4), // ECAM+4: COMMAND.MEMORY_ENABLE
        movz(0, 0xBABE, 0),
        movk(0, 0xCAFE, 16),
        str_w_uoff(0, 5, 0),  // BAR[0] = 0xCAFEBABE
        ldr_w_uoff(0, 5, 0),  // readback
        str_w_uoff(0, 6, 20), // results[20]
        // ── Park in WFI ───────────────────────────────────────
        wfi(),
    ];

    let binary: Vec<u8> = prog.iter().flat_map(|w| w.to_le_bytes()).collect();
    cpu.load_binary(&binary, 0);

    // ── Execute ───────────────────────────────────────────────
    let consumed = cpu.exec(500).expect("CPU exec");
    assert!(
        cpu.is_waiting_for_interrupt(),
        "CPU should stop at WFI after the program"
    );
    assert_eq!(consumed, prog.len() as u64);

    // ── Verify UART output ────────────────────────────────────
    let uart_out = uart.take_output();
    assert_eq!(uart_out, b"SoC\n", "UART should contain 'SoC\\n'");

    // ── Verify DMA ────────────────────────────────────────────
    let dma_status = dram.read(RESULT_OFF, MemAccessSize::U32).unwrap();
    assert_eq!(dma_status, 1, "DMA should be done (status=1)");

    let dma_word0 = dram.read(RESULT_OFF + 4, MemAccessSize::U32).unwrap();
    assert_eq!(dma_word0, 0xDEAD_BEEF, "DMA copy word 0 mismatch");

    let dma_word1 = dram.read(RESULT_OFF + 8, MemAccessSize::U32).unwrap();
    assert_eq!(dma_word1, 0xCAFE_FACE, "DMA copy word 1 mismatch");

    // ── Verify VirtIO ─────────────────────────────────────────
    let virtio_magic = dram.read(RESULT_OFF + 12, MemAccessSize::U32).unwrap();
    assert_eq!(virtio_magic, 0x74726976, "VirtIO magic mismatch");

    let vtx = virtio.tx_output();
    assert_eq!(vtx, b"OK", "VirtIO TX should contain 'OK'");

    // ── Verify PCIe ───────────────────────────────────────────
    let pcie_id = dram.read(RESULT_OFF + 16, MemAccessSize::U32).unwrap();
    assert_eq!(pcie_id & 0xFFFF, 0x8086, "PCIe vendor_id mismatch (Intel)");
    assert_eq!((pcie_id >> 16) & 0xFFFF, 0x15B8, "PCIe device_id mismatch");

    let pcie_rb = dram.read(RESULT_OFF + 20, MemAccessSize::U32).unwrap();
    assert_eq!(pcie_rb, 0xCAFE_BABE, "PCIe BAR readback mismatch");

    // Verify BAR memory directly
    assert_eq!(nic_mem.read(0, MemAccessSize::U32).unwrap(), 0xCAFE_BABE);
}

// ── VirtIO MMIO console fixture ──────────────────────────────────────────
//
// Moved out of the virtio-console production crate: this legacy MMIO stub
// is only exercised by this integration test.

// VirtIO MMIO console device (legacy stub) — simplified transport v2 with
// direct data ports. Used by the heterogeneous reference platforms; the
// virtio-pci console backend lives in the parent crate.
//
// Register map (VirtIO MMIO transport v2):
//   0x000  MagicValue      (R)   0x74726976
//   0x004  Version         (R)   2
//   0x008  DeviceID        (R)   3 (console)
//   0x00C  VendorID        (R)   0x554D4551
//   0x010  DeviceFeatures  (R)
//   0x020  DeviceFeaturesSel (W)
//   0x030  DriverFeatures  (W)
//   0x034  DriverFeaturesSel (W)
//   0x044  QueueSel        (W)
//   0x050  QueueReady      (RW)
//   0x060  QueueNotify     (W)
//   0x064  InterruptStatus (R)
//   0x068  InterruptACK    (W)
//   0x070  Status          (RW)
//   0x100  TX data port    (W)   byte appended to tx_buf
//   0x108  RX data port    (R)   byte popped from rx_buf (0 if empty)

use rhetsim_core::error::RhetResult;
use rhetsim_core::sync::RwLockExt;
use rhetsim_core::unit::{Unit, UnitId};
use std::collections::VecDeque;
use std::sync::RwLock;

const VIRTIO_MAGIC: u32 = 0x74726976;
const VIRTIO_VERSION: u32 = 2;
const VIRTIO_DEVICE_ID_CONSOLE: u32 = 3;
const VIRTIO_VENDOR_ID: u32 = 0x554D4551;

const REG_MAGIC: u64 = 0x000;
const REG_VERSION: u64 = 0x004;
const REG_DEVICE_ID: u64 = 0x008;
const REG_VENDOR_ID: u64 = 0x00C;
const REG_DEVICE_FEATURES: u64 = 0x010;
const REG_DEVICE_FEATURES_SEL: u64 = 0x020;
const REG_DRIVER_FEATURES: u64 = 0x030;
const REG_DRIVER_FEATURES_SEL: u64 = 0x034;
const REG_QUEUE_SEL: u64 = 0x044;
const REG_QUEUE_READY: u64 = 0x050;
const REG_QUEUE_NOTIFY: u64 = 0x060;
const REG_INTERRUPT_STATUS: u64 = 0x064;
const REG_INTERRUPT_ACK: u64 = 0x068;
const REG_STATUS: u64 = 0x070;
const REG_TX_DATA: u64 = 0x100;
const REG_RX_DATA: u64 = 0x108;

const REG_SIZE: u64 = 0x200;

struct VirtioState {
    status: u32,
    interrupt_status: u32,
    queue_sel: u32,
    queue_ready: u32,
    driver_features: u32,
}

pub struct MmioConsole {
    id: UnitId,
    base: u64,
    state: RwLock<VirtioState>,
    tx_buf: RwLock<Vec<u8>>,
    rx_buf: RwLock<VecDeque<u8>>,
}

impl MmioConsole {
    pub fn new(id: &str, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            state: RwLock::new(VirtioState {
                status: 0,
                interrupt_status: 0,
                queue_sel: 0,
                queue_ready: 0,
                driver_features: 0,
            }),
            tx_buf: RwLock::new(Vec::new()),
            rx_buf: RwLock::new(VecDeque::new()),
        }
    }

    pub fn tx_output(&self) -> Vec<u8> {
        self.tx_buf.read_or_recover().clone()
    }

    pub fn push_rx(&self, data: &[u8]) {
        let mut rx = self.rx_buf.write_or_recover();
        rx.extend(data);
        let mut st = self.state.write_or_recover();
        st.interrupt_status |= 1;
    }
}

impl Unit for MmioConsole {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "virtio-console"
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut st = self.state.write_or_recover();
        st.status = 0;
        st.interrupt_status = 0;
        st.queue_sel = 0;
        st.queue_ready = 0;
        st.driver_features = 0;
        self.tx_buf.write_or_recover().clear();
        self.rx_buf.write_or_recover().clear();
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    MmioConsole {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for MmioConsole {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        REG_SIZE
    }

    fn read(&self, offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        let st = self.state.read_or_recover();
        Ok(match offset {
            REG_MAGIC => VIRTIO_MAGIC as u64,
            REG_VERSION => VIRTIO_VERSION as u64,
            REG_DEVICE_ID => VIRTIO_DEVICE_ID_CONSOLE as u64,
            REG_VENDOR_ID => VIRTIO_VENDOR_ID as u64,
            REG_DEVICE_FEATURES => 0,
            REG_QUEUE_READY => st.queue_ready as u64,
            REG_INTERRUPT_STATUS => st.interrupt_status as u64,
            REG_STATUS => st.status as u64,
            REG_RX_DATA => {
                drop(st);
                let mut rx = self.rx_buf.write_or_recover();
                rx.pop_front().unwrap_or(0) as u64
            }
            _ => 0,
        })
    }

    fn write(&self, offset: u64, _size: MemAccessSize, val: u64) -> RhetResult<()> {
        match offset {
            REG_DEVICE_FEATURES_SEL | REG_DRIVER_FEATURES_SEL => {}
            REG_DRIVER_FEATURES => {
                self.state.write_or_recover().driver_features = val as u32;
            }
            REG_QUEUE_SEL => {
                self.state.write_or_recover().queue_sel = val as u32;
            }
            REG_QUEUE_READY => {
                self.state.write_or_recover().queue_ready = val as u32;
            }
            REG_QUEUE_NOTIFY => {}
            REG_INTERRUPT_ACK => {
                let mut st = self.state.write_or_recover();
                st.interrupt_status &= !(val as u32);
            }
            REG_STATUS => {
                self.state.write_or_recover().status = val as u32;
            }
            REG_TX_DATA => {
                self.tx_buf.write_or_recover().push(val as u8);
            }
            _ => {}
        }
        Ok(())
    }
}
