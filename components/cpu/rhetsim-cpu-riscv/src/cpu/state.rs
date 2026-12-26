//! Hart state, construction and configuration for the RISC-V CPU.

use crate::cpu::debug::DebugState;
use crate::cpu::irq::IRQ_LINE_COUNT;
use crate::cpu::memory::access_world;
use crate::cpu::ops::CpuOps;
use crate::cpu::smp::AtomicMonitor;
use crate::engine::jit::JitEngine;
use crate::isa::arch::ArchState;
use crate::isa::profile::RiscvCpuType;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{DirectMemory, MemAccessSize};
use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
use rhetsim_kit::unit::UnitId;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Opt-in MTTCG context. Present only when the hart runs under a free-running
/// runtime with a shared clock.
pub(crate) struct MttcgContext {
    /// CLINT `mtime` atomic; the `time` CSR and Sstc read it.
    pub(crate) clock: Arc<AtomicU64>,
    /// Bumped by every FENCE.I; remote changes invalidate this hart's JIT the
    /// next time it polls interrupts.
    pub(crate) fence_epoch: Arc<AtomicU64>,
    pub(crate) last_fence_epoch: u64,
    /// Serializes AMO/LR/SC across harts.
    pub(crate) monitor: Arc<AtomicMonitor>,
}

pub struct RiscvCpu {
    pub(crate) id: UnitId,
    pub(crate) arch: ArchState,
    pub(crate) mem_base: u64,
    /// Boot handoff state set by prepare_boot and applied at realize.
    pub(crate) boot_entry: Option<u64>,
    pub(crate) boot_dtb_addr: Option<u64>,
    /// Bus initiator id for this hart (distinct from `mhartid`). Platforms
    /// with per-core local CLINT/PLIC views route MMIO by this id.
    pub(crate) initiator: u32,
    /// Shared virtual clock (the CLINT mtime) overriding the per-hart
    /// instruction counter, so every hart observes the same `time` value.
    pub(crate) time_source: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    pub(crate) bus: Arc<MemBus>,
    pub(crate) mttcg: Option<MttcgContext>,
    pub jit: Option<JitEngine>,
    /// Single-hart JIT fast-TLB direct backing store, also validated by the
    /// MemBus mapping on every fill (full-page mapping, attributes, security
    /// world, initiator visibility, PMP and direct-handle identity). Disabled
    /// for MTTCG shared-monitor runs, multi-hart scopes and any platform that
    /// does not grant the exclusive direct-memory lease.
    pub(crate) direct_memory: Option<DirectMemory>,
    /// Last MemBus mapping generation observed for fast-TLB invalidation.
    pub(crate) fast_tlb_bus_epoch: u64,
    /// Page fault raised by a JIT data-access helper, delivered on block exit.
    pub(crate) jit_fault: Option<(u64, u64)>,
    // Diagnostic counters emitted at DEBUG under the `rhetsim::jit` target.
    pub(crate) slow_loads: u64,
    pub(crate) slow_stores: u64,
    pub(crate) sfence_count: u64,
    pub(crate) satp_writes: u64,
    pub(crate) irq_lines: [Option<Arc<dyn IrqLineSource>>; IRQ_LINE_COUNT],
    /// `mip.STIP`/`mip.SSIP`/`mip.SEIP` were raised by the platform supervisor
    /// lines and must be cleared when the line deasserts (M-mode software
    /// latches the same bits for SBI timer/external injection and must keep
    /// working).
    pub(crate) stip_line_owned: bool,
    pub(crate) ssip_line_owned: bool,
    pub(crate) seip_line_owned: bool,
    pub(crate) debug: DebugState,
}

impl Deref for RiscvCpu {
    type Target = ArchState;

    fn deref(&self) -> &Self::Target {
        &self.arch
    }
}

impl DerefMut for RiscvCpu {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.arch
    }
}

impl RiscvCpu {
    pub fn with_bus(id: &str, bus: Arc<MemBus>, mem_base: u64) -> Self {
        Self::with_bus_type(id, bus, mem_base, RiscvCpuType::default())
    }

    pub fn with_bus_type(
        id: &str,
        bus: Arc<MemBus>,
        mem_base: u64,
        cpu_type: RiscvCpuType,
    ) -> Self {
        Self {
            id: UnitId::new(id),
            arch: ArchState::new(cpu_type, mem_base),
            mem_base,
            boot_entry: None,
            boot_dtb_addr: None,
            initiator: 0,
            time_source: None,
            bus,
            mttcg: None,
            jit: Some(JitEngine::new_for(cpu_type)),
            direct_memory: None,
            fast_tlb_bus_epoch: 0,
            jit_fault: None,
            slow_loads: 0,
            slow_stores: 0,
            sfence_count: 0,
            satp_writes: 0,
            irq_lines: std::array::from_fn(|_| None),
            stip_line_owned: false,
            ssip_line_owned: false,
            seip_line_owned: false,
            debug: DebugState::default(),
        }
    }

    /// Load `data` at `offset` bytes from `mem_base`, returning an error
    /// instead of truncating or silently dropping bus write failures.
    pub fn load_binary(&mut self, data: &[u8], offset: u64) -> RhetResult<()> {
        let id = self.id.as_str().to_string();
        self.validate_load_range(offset, data.len() as u64)?;
        let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "RISC-V CPU '{id}': load offset 0x{offset:x} overflows address space"
            ))
        })?;
        let world = access_world(self.priv_mode);
        for (i, &byte) in data.iter().enumerate() {
            let current = addr.checked_add(i as u64).ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "RISC-V CPU '{id}': load address overflows at offset 0x{offset:x}"
                ))
            })?;
            self.bus
                .write(current, MemAccessSize::U8, byte as u64, 0, world)
                .map_err(|error| {
                    RhetError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': load failed at 0x{current:x}: {error}"
                    ))
                })?;
        }
        Ok(())
    }

    pub(crate) fn validate_load_range(&self, offset: u64, len: u64) -> RhetResult<()> {
        let id = self.id.as_str();
        let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "RISC-V CPU '{id}': load offset 0x{offset:x} overflows address space"
            ))
        })?;
        let end = addr.checked_add(len).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "RISC-V CPU '{id}': load range overflows at 0x{offset:x}"
            ))
        })?;
        if len == 0 {
            return Ok(());
        }
        let mappings = self.bus.dump_mappings(Some(0));
        let mut cursor = addr;
        while cursor < end {
            let Some(mapping) = mappings
                .iter()
                .filter(|mapping| {
                    mapping.attrs.writable
                        && mapping.size > 0
                        && cursor >= mapping.base
                        && cursor < mapping.base.saturating_add(mapping.size)
                })
                .max_by_key(|mapping| mapping.base)
            else {
                return Err(RhetError::InvalidConfig(format!(
                    "RISC-V CPU '{id}': load range [0x{addr:x}..0x{end:x}) is not backed by writable memory"
                )));
            };
            let next = mapping.base.saturating_add(mapping.size).min(end);
            if next <= cursor {
                break;
            }
            cursor = next;
        }
        if cursor < end {
            return Err(RhetError::InvalidConfig(format!(
                "RISC-V CPU '{id}': load range [0x{addr:x}..0x{end:x}) is not backed by writable memory"
            )));
        }
        Ok(())
    }

    pub(crate) fn fill_zero(&mut self, offset: u64, len: u64) -> RhetResult<()> {
        if len == 0 {
            return Ok(());
        }
        let id = self.id.as_str().to_string();
        self.validate_load_range(offset, len)?;
        let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "RISC-V CPU '{id}': zero-fill offset 0x{offset:x} overflows address space"
            ))
        })?;
        let world = access_world(self.priv_mode);
        for i in 0..len {
            let current = addr.checked_add(i).ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "RISC-V CPU '{id}': zero-fill address overflows at offset 0x{offset:x}"
                ))
            })?;
            self.bus
                .write(current, MemAccessSize::U8, 0, 0, world)
                .map_err(|error| {
                    RhetError::InvalidConfig(format!(
                        "RISC-V CPU '{id}': zero-fill failed at 0x{current:x}: {error}"
                    ))
                })?;
        }
        Ok(())
    }

    /// Apply the architecture boot handoff recorded by `prepare_boot`:
    /// a0 = hart id, a1 = DTB address (when declared), pc = entry.
    pub(crate) fn apply_boot_handoff(&mut self, hart: u32) {
        self.set_reg(10, u64::from(hart));
        if let Some(dtb) = self.boot_dtb_addr {
            self.set_reg(11, dtb);
        }
        if let Some(entry) = self.boot_entry {
            self.pc = entry;
        }
    }

    /// Enable opt-in MTTCG on this hart. Must be called before the hart starts
    /// executing so generated blocks use the MTTCG fence semantics.
    ///
    /// Idempotent: re-enabling across scheduler slices must not reset
    /// `last_fence_epoch`, or a remote FENCE.I raised in the previous slice
    /// would become invisible to this hart.
    pub fn enable_mttcg(
        &mut self,
        clock: Arc<AtomicU64>,
        fence_epoch: Arc<AtomicU64>,
        monitor: Arc<AtomicMonitor>,
    ) {
        if self.mttcg.is_none() {
            let last_fence_epoch = fence_epoch.load(Ordering::Acquire);
            self.mttcg = Some(MttcgContext {
                clock,
                fence_epoch,
                last_fence_epoch,
                monitor,
            });
            if let Some(jit) = self.jit.as_mut() {
                jit.set_mttcg(true);
            }
            // MTTCG runs harts on independent host threads. The single-thread
            // raw fast-TLB path would be a data race on shared guest RAM, so
            // drop the direct-memory handle and invalidate cached entries; all
            // accesses then go through the synchronized MemBus.
            self.disable_direct_memory();
        }
    }

    /// Arm the single-hart direct-memory fast-TLB handle.
    ///
    /// The handle carries the stable-backing contract supplied by
    /// `MachineCoreControl::set_direct_memory`. MTTCG shared-monitor harts
    /// ignore the request and keep the synchronized MemBus path.
    pub fn enable_direct_memory(&mut self, direct: DirectMemory) {
        if self.mttcg.is_some() || direct.ptr().is_null() || direct.size() == 0 {
            return;
        }
        self.direct_memory = Some(direct);
        self.fast_tlb_bus_epoch = self.bus.mapping_epoch();
        self.arch.flush_fast_tlb();
    }

    /// Drop the single-thread raw direct-memory fast-TLB handle and flush
    /// cached direct entries. The free-running engine calls this for every
    /// hart unless the scope holds an exclusive single-hart direct lease.
    pub fn disable_direct_memory(&mut self) {
        self.direct_memory = None;
        self.arch.flush_fast_tlb();
    }

    /// Flush cached fast-TLB entries when the MemBus mapping table or access
    /// policy epoch changed (dynamic map/unmap, checker enable, ...).
    #[inline]
    pub(crate) fn sync_fast_tlb(&mut self) {
        if self.direct_memory.is_none() {
            return;
        }
        let epoch = self.bus.mapping_epoch();
        if epoch != self.fast_tlb_bus_epoch {
            self.fast_tlb_bus_epoch = epoch;
            self.arch.flush_fast_tlb();
        }
    }

    pub fn is_mttcg(&self) -> bool {
        self.mttcg.is_some()
    }

    pub fn jit_enabled(&self) -> bool {
        self.jit.is_some()
    }

    /// Split the hart into architectural state and the machine environment
    /// used by ISA execution.
    pub(crate) fn split_for_isa(&mut self) -> (&mut ArchState, CpuOps<'_>) {
        let RiscvCpu {
            arch,
            initiator,
            bus,
            mttcg,
            jit,
            time_source,
            irq_lines,
            stip_line_owned,
            ssip_line_owned,
            seip_line_owned,
            satp_writes,
            direct_memory,
            fast_tlb_bus_epoch,
            ..
        } = self;
        (
            arch,
            CpuOps {
                bus,
                initiator: *initiator,
                mttcg,
                jit,
                time_source,
                irq_lines,
                stip_line_owned,
                ssip_line_owned,
                seip_line_owned,
                satp_writes,
                direct: *direct_memory,
                bus_epoch: fast_tlb_bus_epoch,
            },
        )
    }

    /// Split the hart with an externally owned JIT engine slot. Used by the
    /// batched cold-interpreter path so the engine stays out of `self.jit`
    /// while still observing FENCE.I/CSR invalidation hooks.
    pub(crate) fn split_for_isa_with<'a>(
        &'a mut self,
        jit: &'a mut Option<JitEngine>,
    ) -> (&'a mut ArchState, CpuOps<'a>) {
        let RiscvCpu {
            arch,
            initiator,
            bus,
            mttcg,
            time_source,
            irq_lines,
            stip_line_owned,
            ssip_line_owned,
            seip_line_owned,
            satp_writes,
            direct_memory,
            fast_tlb_bus_epoch,
            ..
        } = self;
        (
            arch,
            CpuOps {
                bus,
                initiator: *initiator,
                mttcg,
                jit,
                time_source,
                irq_lines,
                stip_line_owned,
                ssip_line_owned,
                seip_line_owned,
                satp_writes,
                direct: *direct_memory,
                bus_epoch: fast_tlb_bus_epoch,
            },
        )
    }

    /// Carry-less multiply helper kept at the CPU API for compatibility.
    pub fn clmul(a: u64, b: u64) -> (u64, u64) {
        ArchState::clmul(a, b)
    }
}
