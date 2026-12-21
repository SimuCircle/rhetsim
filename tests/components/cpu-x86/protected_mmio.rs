//! Protected-mode MMIO test: a 32-bit flat payload writes to and reads from a
//! device mapped on a MemBus. Skipped when /dev/kvm is unavailable.

#![cfg(all(feature = "kvm", target_arch = "x86_64"))]

#[path = "../../support/mod.rs"]
mod support;

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::RhetResult;
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_cpu_x86::{CpuMode, KvmCpu};
use std::sync::{Arc, Mutex};

const MMIO_BASE: u64 = 0xf000_0000;
const MMIO_SIZE: u64 = 0x1000;

struct MockMmio {
    reads: Mutex<Vec<(u64, MemAccessSize)>>,
    writes: Mutex<Vec<(u64, u64)>>,
}

impl MockMmio {
    fn new() -> Self {
        Self {
            reads: Mutex::new(Vec::new()),
            writes: Mutex::new(Vec::new()),
        }
    }
}

impl MemTarget for MockMmio {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        MMIO_SIZE
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        self.reads.lock().unwrap().push((offset, size));
        Ok(0xcafe_babe)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        let _ = size;
        self.writes.lock().unwrap().push((offset, val));
        Ok(())
    }
}

/// 32-bit protected-mode code:
///   mov dword ptr [0xf0000000], 0x12345678
///   mov eax, dword ptr [0xf0000004]
///   hlt
fn mmio_payload() -> Vec<u8> {
    let mut code = Vec::new();
    // C7 05 <disp32> <imm32>
    code.extend_from_slice(&[0xc7, 0x05]);
    code.extend_from_slice(&(MMIO_BASE as u32).to_le_bytes());
    code.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    // A1 <disp32>
    code.push(0xa1);
    code.extend_from_slice(&((MMIO_BASE + 4) as u32).to_le_bytes());
    code.push(0xf4); // hlt
    code
}

#[test]
fn protected32_routes_mmio_to_bus() {
    if !support::require_kvm("x86 KVM MMIO test") {
        return;
    }

    let mmio = Arc::new(MockMmio::new());
    let mut bus = MemBus::new("mmio-test");
    bus.map(
        mmio.clone() as Arc<dyn MemTarget>,
        MMIO_BASE,
        MemAttrs::rw(),
        None,
    )
    .expect("map MMIO target");

    let mut cpu =
        KvmCpu::new_with_mode("cpu0", 16 * 1024 * 1024, CpuMode::Protected32).expect("create CPU");
    cpu.set_bus(Arc::new(bus));
    cpu.load(0x1000, &mmio_payload())
        .expect("load protected-mode payload");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");

    let exits = cpu.run().expect("run vCPU");
    assert!(exits > 0);
    assert!(cpu.halted());

    let writes = mmio.writes.lock().unwrap();
    assert_eq!(writes.as_slice(), &[(0, 0x1234_5678)]);
    let reads = mmio.reads.lock().unwrap();
    assert_eq!(reads.as_slice(), &[(4, MemAccessSize::U32)]);
}

#[test]
fn unmapped_mmio_without_bus_reads_ones_and_ignores_writes() {
    if !support::require_kvm("x86 KVM MMIO test") {
        return;
    }

    let mut payload = Vec::new();
    // mov dword ptr [MMIO_BASE], 0x12345678 (ignored)
    payload.extend_from_slice(&[0xc7, 0x05]);
    payload.extend_from_slice(&(MMIO_BASE as u32).to_le_bytes());
    payload.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    // mov eax, dword ptr [MMIO_BASE + 4] (returns all ones)
    payload.push(0xa1);
    payload.extend_from_slice(&((MMIO_BASE + 4) as u32).to_le_bytes());
    // mov dword ptr [0x2000], eax
    payload.push(0xa3);
    payload.extend_from_slice(&0x2000u32.to_le_bytes());
    payload.push(0xf4); // hlt

    let mut cpu =
        KvmCpu::new_with_mode("cpu0", 16 * 1024 * 1024, CpuMode::Protected32).expect("create CPU");
    cpu.load(0x1000, &payload)
        .expect("load protected-mode payload");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");

    let exits = cpu.run().expect("unmapped MMIO must not fail the VM");
    assert!(exits > 0);
    assert!(cpu.halted());
    assert_eq!(cpu.read_guest(0x2000, 4).expect("read result"), [0xff; 4]);
}
