//! Test-only RISC-V CPU construction with a bus-backed RAM device.
//!
//! Production CPUs always receive their memory bus from the realizer; unit
//! tests attach a `Dram` target to a `MemBus` instead of relying on a flat
//! in-CPU memory backend.

use rhetsim_core::boot::MachineCoreControl;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_cpu_riscv::{RiscvCpu, RiscvCpuType};
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

/// Build an AArch64 CPU with `mem_size` bytes of DRAM mapped at `mem_base`.
#[allow(dead_code)]
pub fn arm_cpu_with_ram(id: &str, mem_size: usize, mem_base: u64) -> rhetsim_cpu_arm::ArmCpu {
    let dram = Arc::new(Dram::with_base("dram0", mem_size, mem_base));
    let mut bus = MemBus::new("sys-bus");
    bus.map(dram as Arc<dyn MemTarget>, mem_base, MemAttrs::rw(), None)
        .expect("map test DRAM");
    rhetsim_cpu_arm::ArmCpu::with_bus(id, Arc::new(bus), mem_base)
}

/// Build a RISC-V CPU with `mem_size` bytes of DRAM mapped at `mem_base`.
#[allow(dead_code)]
pub fn cpu_with_ram(id: &str, mem_size: usize, mem_base: u64) -> RiscvCpu {
    cpu_with_ram_type(id, mem_size, mem_base, RiscvCpuType::default())
}

/// Build a RISC-V CPU with a specific profile and bus-backed DRAM.
#[allow(dead_code)]
pub fn cpu_with_ram_type(
    id: &str,
    mem_size: usize,
    mem_base: u64,
    cpu_type: RiscvCpuType,
) -> RiscvCpu {
    let dram = Arc::new(Dram::with_base("dram0", mem_size, mem_base));
    let mut bus = MemBus::new("sys-bus");
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        mem_base,
        MemAttrs::rw(),
        None,
    )
    .expect("map test DRAM");
    let (ptr, base, size) = dram.host_info();
    let mut cpu = RiscvCpu::with_bus_type(id, Arc::new(bus), mem_base, cpu_type);
    MachineCoreControl::set_direct_memory(&mut cpu, ptr, base, size);
    cpu
}
