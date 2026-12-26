//! Machine-side implementation of the ISA memory/environment contract.

use crate::cpu::memory::{
    access_world, clear_reservation_overlap, direct_read, direct_write, fill_direct_fast_tlb,
    phys_read_mem, phys_read_mem_checked, phys_write_mem, phys_write_mem_checked,
    read_segments_mem, translate_mem, translate_segments_mem, write_segments_reserved,
    AccessSegments,
};
use crate::cpu::state::{MttcgContext, RiscvCpu};
use crate::cpu::trap::check_interrupt_state;
use crate::cpu::wfi::time_value;
use crate::engine::jit::JitEngine;
use crate::isa::arch::{ArchState, Reservation};
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{AccessType, PageFault};
use crate::isa::pmp;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{AtomicOp, DirectMemory, MemAccessKind, MemAccessSize};
use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
use rhetsim_kit::security::SecurityWorld;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(crate) struct CpuOps<'a> {
    pub(crate) bus: &'a MemBus,
    pub(crate) initiator: u32,
    pub(crate) mttcg: &'a mut Option<MttcgContext>,
    pub(crate) jit: &'a mut Option<JitEngine>,
    pub(crate) time_source: &'a Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    pub(crate) irq_lines: &'a [Option<Arc<dyn IrqLineSource>>],
    pub(crate) stip_line_owned: &'a mut bool,
    pub(crate) ssip_line_owned: &'a mut bool,
    pub(crate) seip_line_owned: &'a mut bool,
    pub(crate) satp_writes: &'a mut u64,
    /// Single-hart exclusive direct-memory lease (same handle as the CPU).
    pub(crate) direct: Option<DirectMemory>,
    /// Shared fast-TLB mapping epoch cell for interpreter direct accesses.
    pub(crate) bus_epoch: &'a mut u64,
}

impl CpuOps<'_> {
    /// Refresh the fast-TLB epoch so interpreter direct accesses observe any
    /// MemBus mapping/policy change.
    fn sync_direct_epoch(&mut self, state: &mut ArchState) {
        let epoch = self.bus.mapping_epoch();
        if epoch != *self.bus_epoch {
            *self.bus_epoch = epoch;
            state.flush_fast_tlb();
        }
    }

    fn direct_access_shape(va: u64, size: usize) -> bool {
        matches!(size, 1 | 2 | 4 | 8) && (va & 0xFFF) as usize + size <= 0x1000
    }

    fn direct_host_ready(
        &self,
        state: &ArchState,
        direct: DirectMemory,
        va: u64,
        pa: u64,
        size: usize,
        access: AccessType,
    ) -> bool {
        let secure = access_world(state.priv_mode) == SecurityWorld::Secure;
        let table = match access {
            AccessType::Load => &state.read_fast_tlb,
            AccessType::Store => &state.write_fast_tlb,
            AccessType::Fetch => &state.read_fast_tlb,
        };
        if table.direct_host_addr(va, secure, pa >> 12).is_some() {
            return true;
        }
        let fill_access = match access {
            AccessType::Fetch => AccessType::Load,
            other => other,
        };
        let _ = size;
        fill_direct_fast_tlb(state, self.bus, self.initiator, direct, va, pa, fill_access)
    }

    /// Interpreter instruction fetch fast path: serve a cached direct page
    /// translation, or validate and cache one after a normal fetch
    /// translation. Returns `None` on faults or unsupported page boundaries so
    /// the existing slow fetch path reports exact trap state.
    pub(crate) fn interpreter_fetch_word(&mut self, state: &mut ArchState, pc: u64) -> Option<u32> {
        if (pc & 0xFFF) > 0xFFC || pc & 1 != 0 {
            return None;
        }
        if let Some(direct) = self.direct {
            if self.mttcg.is_none() {
                self.sync_direct_epoch(state);
                if let Some(host_addr) = state.fetch_cache_lookup(pc) {
                    // SAFETY: entries are filled only after whole-page fetch
                    // PMP and direct-mapping validation; the page-offset check
                    // above keeps this 4-byte read inside the validated page.
                    return Some(unsafe { std::ptr::read_unaligned(host_addr as *const u32) });
                }
                let pa = self.translate(state, pc, AccessType::Fetch, 4).ok()?;
                let va_page = pc >> 12;
                let pa_page = pa & !0xFFF;
                let mode = state.effective_priv(AccessType::Fetch);
                if pmp::check(&state.csr, mode, pa_page, 0x1000, AccessType::Fetch) {
                    let world = access_world(state.priv_mode);
                    if let Some(host_page) = self.bus.direct_page_host_addr(
                        direct,
                        pa_page,
                        MemAccessKind::Read,
                        self.initiator,
                        world,
                    ) {
                        let addend = host_page.wrapping_sub(va_page << 12);
                        state.fetch_cache_fill(pc, addend);
                        let host_addr = addend.wrapping_add(pc);
                        // SAFETY: same validated direct page mapping as above.
                        return Some(unsafe { std::ptr::read_unaligned(host_addr as *const u32) });
                    }
                }
                if pa & 3 != 0 {
                    return None;
                }
                return self
                    .fetch_read(state, pc, pa, 4)
                    .ok()
                    .map(|word| word as u32);
            }
        }
        let pa = self.translate(state, pc, AccessType::Fetch, 4).ok()?;
        if pa & 3 != 0 {
            return None;
        }
        self.fetch_read(state, pc, pa, 4)
            .ok()
            .map(|word| word as u32)
    }
}

pub(crate) fn fence_i_impl(mttcg: &mut Option<MttcgContext>, jit: &mut Option<JitEngine>) {
    if let Some(ctx) = mttcg.as_mut() {
        let next = ctx
            .fence_epoch
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        ctx.last_fence_epoch = next;
    }
    invalidate_code_impl(jit);
}

pub(crate) fn invalidate_code_impl(jit: &mut Option<JitEngine>) {
    if let Some(jit) = jit.as_mut() {
        jit.invalidate_all();
    }
}

fn amo_op(funct5: u8) -> AtomicOp {
    match funct5 {
        0x01 => AtomicOp::Swap,
        0x00 => AtomicOp::Add,
        0x04 => AtomicOp::Xor,
        0x0C => AtomicOp::And,
        0x08 => AtomicOp::Or,
        0x10 => AtomicOp::Min,
        0x14 => AtomicOp::Max,
        0x18 => AtomicOp::MinU,
        0x1C => AtomicOp::MaxU,
        _ => AtomicOp::Add,
    }
}

impl CpuOps<'_> {
    fn phys_atomic_load(
        &self,
        state: &ArchState,
        addr: u64,
        size: MemAccessSize,
    ) -> RhetResult<u64> {
        self.bus
            .atomic_load(addr, size, self.initiator, access_world(state.priv_mode))
    }

    fn phys_atomic_rmw(
        &mut self,
        state: &ArchState,
        addr: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        self.bus.atomic_rmw(
            addr,
            size,
            op,
            src,
            self.initiator,
            access_world(state.priv_mode),
        )
    }

    fn phys_atomic_cas(
        &mut self,
        state: &ArchState,
        addr: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        self.bus.atomic_cas(
            addr,
            size,
            expected,
            new,
            self.initiator,
            access_world(state.priv_mode),
        )
    }

    pub(crate) fn translate_segments(
        &mut self,
        state: &mut ArchState,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<AccessSegments, PageFault> {
        translate_segments_mem(state, self.bus, self.initiator, va, access, size)
    }
}

fn amo_checked_value(
    ops: &mut CpuOps<'_>,
    state: &mut ArchState,
    funct5: u8,
    funct3: u8,
    src2: u64,
    pa: u64,
) -> RhetResult<u64> {
    let is_word = funct3 == 2;
    let byte_size = if is_word { 4usize } else { 8usize };
    let bit_mask = if is_word { 0xFFFF_FFFFu64 } else { u64::MAX };
    let rd_value;

    if let Some(monitor) = ops.mttcg.as_ref().map(|ctx| Arc::clone(&ctx.monitor)) {
        let size = if is_word {
            MemAccessSize::U32
        } else {
            MemAccessSize::U64
        };
        let hart = state.csr.mhartid;
        match funct5 {
            0x02 => {
                // LR: load and register a reservation keyed by hart/PA/size.
                // Holding the monitor across load+reserve prevents a store
                // from slipping between the load and the epoch snapshot.
                let raw = {
                    let mut reservation = monitor.lock();
                    let raw = ops.phys_atomic_load(state, pa, size)?;
                    reservation.reserve(hart, pa, byte_size as u8, raw & bit_mask);
                    raw
                };
                let masked = raw & bit_mask;
                let val = if is_word {
                    raw as i32 as i64 as u64
                } else {
                    raw
                };
                state.reservation = Some(Reservation {
                    pa,
                    size: byte_size as u8,
                    value: masked,
                });
                rd_value = val;
            }
            0x03 => {
                // SC: the local reservation must still exist (traps and
                // overlapping stores clear it), the monitor must have no
                // newer store/AMO/SC epoch, and the memory value must
                // still match. The store itself is an independent atomic
                // write; success never depends on a CAS against the
                // LR-loaded value, so value ABA cannot fake success.
                let local = state.reservation.take();
                let expected = match local {
                    Some(res) if res.pa == pa && res.size as usize == byte_size => {
                        Some(res.value & bit_mask)
                    }
                    _ => None,
                };
                let mut reservation = monitor.lock();
                let mut success = false;
                if let Some(expected) = expected {
                    if let Some(observed) = reservation.check_reservation(hart, pa, byte_size as u8)
                    {
                        if observed & bit_mask == expected {
                            match ops.phys_atomic_load(state, pa, size) {
                                Ok(current) => {
                                    let current = current & bit_mask;
                                    if current == expected {
                                        match ops.phys_atomic_cas(
                                            state,
                                            pa,
                                            size,
                                            current,
                                            src2 & bit_mask,
                                        ) {
                                            Ok(old) if old & bit_mask == current => {
                                                reservation.sc_done();
                                                success = true;
                                            }
                                            Ok(_) => {}
                                            Err(error) => {
                                                reservation.clear(hart);
                                                drop(reservation);
                                                return Err(error);
                                            }
                                        }
                                    }
                                }
                                Err(error) => {
                                    reservation.clear(hart);
                                    drop(reservation);
                                    return Err(error);
                                }
                            }
                        }
                    }
                }
                reservation.clear(hart);
                drop(reservation);
                rd_value = if success { 0 } else { 1 };
            }
            _ => {
                let op = amo_op(funct5);
                let mut reservation = monitor.lock();
                let raw_old = ops.phys_atomic_rmw(state, pa, size, op, src2)?;
                reservation.amo_done();
                drop(reservation);
                let old = if is_word {
                    raw_old as i32 as i64 as u64
                } else {
                    raw_old
                };
                rd_value = old;
            }
        }
        if funct5 != 0x02 {
            state.reservation = None;
        }
        return Ok(rd_value);
    }

    match funct5 {
        0x02 => {
            // LR
            let raw = phys_read_mem_checked(ops.bus, ops.initiator, state, pa, byte_size)?;
            let val = if is_word {
                raw as i32 as i64 as u64
            } else {
                raw
            };
            rd_value = val;
            state.reservation = Some(Reservation {
                pa,
                size: byte_size as u8,
                value: raw & bit_mask,
            });
        }
        0x03 => {
            // SC: check address, size and value, then write atomically in
            // this single-thread path. Any mismatch is a normal SC failure.
            let reservation = state.reservation.take();
            let mut success = false;
            if let Some(res) = reservation {
                if res.pa == pa && res.size as usize == byte_size {
                    let raw = phys_read_mem_checked(ops.bus, ops.initiator, state, pa, byte_size)?;
                    if raw & bit_mask == res.value & bit_mask {
                        phys_write_mem_checked(
                            ops.bus,
                            ops.initiator,
                            state,
                            pa,
                            byte_size,
                            src2 & bit_mask,
                        )?;
                        success = true;
                    }
                }
            }
            rd_value = if success { 0 } else { 1 };
        }
        _ => {
            state.reservation = None;
            let raw = phys_read_mem_checked(ops.bus, ops.initiator, state, pa, byte_size)?;
            let (old, new_val) = if is_word {
                let old = raw as i32 as i64 as u64;
                let s2 = src2 as i32;
                let o = old as i32;
                let nv = match funct5 {
                    0x01 => src2 as u32,
                    0x00 => o.wrapping_add(s2) as u32,
                    0x04 => (old as u32) ^ (src2 as u32),
                    0x0C => (old as u32) & (src2 as u32),
                    0x08 => (old as u32) | (src2 as u32),
                    0x10 => o.min(s2) as u32,
                    0x14 => o.max(s2) as u32,
                    0x18 => (old as u32).min(src2 as u32),
                    0x1C => (old as u32).max(src2 as u32),
                    _ => old as u32,
                };
                (old, nv as i32 as i64 as u64)
            } else {
                let old = raw;
                let nv = match funct5 {
                    0x01 => src2,
                    0x00 => (old as i64).wrapping_add(src2 as i64) as u64,
                    0x04 => old ^ src2,
                    0x0C => old & src2,
                    0x08 => old | src2,
                    0x10 => (old as i64).min(src2 as i64) as u64,
                    0x14 => (old as i64).max(src2 as i64) as u64,
                    0x18 => old.min(src2),
                    0x1C => old.max(src2),
                    _ => old,
                };
                (old, nv)
            };
            phys_write_mem_checked(ops.bus, ops.initiator, state, pa, byte_size, new_val)?;
            rd_value = old;
        }
    }
    Ok(rd_value)
}

impl RiscvCpu {
    /// Execute one AMO/LR/SC instruction for JIT-generated code. Returns the
    /// value to write to `rd` or the guest trap `(cause, tval)` to deliver.
    pub(crate) fn jit_amo_op(
        &mut self,
        funct5: u8,
        funct3: u8,
        aq: bool,
        rl: bool,
        va: u64,
        src: u64,
    ) -> Result<u64, (u64, u64)> {
        let access = if funct5 == 0x02 {
            AccessType::Load
        } else {
            AccessType::Store
        };
        let size = if funct3 == 2 { 4u64 } else { 8u64 };
        if !va.is_multiple_of(size) {
            let cause = if funct5 == 0x02 { 4 } else { 6 };
            return Err((cause, va));
        }
        let (arch, mut ops) = self.split_for_isa();
        let pa = match ops.translate(arch, va, access, size) {
            Ok(pa) => pa,
            Err(fault) => return Err((fault.cause, fault.tval)),
        };
        if rl {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        let result = amo_checked_value(&mut ops, arch, funct5, funct3, src, pa);
        if aq {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        match result {
            Ok(value) => Ok(value),
            Err(_) => Err((if funct5 == 0x02 { 5 } else { 7 }, va)),
        }
    }
}

impl MemoryOps for CpuOps<'_> {
    fn translate(
        &mut self,
        state: &mut ArchState,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<u64, PageFault> {
        translate_mem(state, self.bus, self.initiator, va, access, size)
    }

    fn phys_read(&mut self, state: &ArchState, addr: u64, size: usize) -> u64 {
        phys_read_mem(self.bus, self.initiator, state, addr, size)
    }

    fn phys_write(&mut self, state: &ArchState, addr: u64, size: usize, value: u64) {
        phys_write_mem(self.bus, self.initiator, state, addr, size, value);
    }

    fn phys_read_checked(&mut self, state: &ArchState, addr: u64, size: usize) -> RhetResult<u64> {
        phys_read_mem_checked(self.bus, self.initiator, state, addr, size)
    }

    fn phys_write_checked(
        &mut self,
        state: &ArchState,
        addr: u64,
        size: usize,
        value: u64,
    ) -> RhetResult<()> {
        phys_write_mem_checked(self.bus, self.initiator, state, addr, size, value)
    }

    fn fetch_read(
        &mut self,
        state: &mut ArchState,
        va: u64,
        pa: u64,
        size: usize,
    ) -> RhetResult<u64> {
        if let Some(direct) = self.direct {
            if self.mttcg.is_none() && Self::direct_access_shape(va, size) {
                self.sync_direct_epoch(state);
                // Fetch translation already checked PMP for the exact
                // instruction bytes; a validated read-table entry (or a
                // whole-page load fill) proves the direct host mapping.
                if self.direct_host_ready(state, direct, va, pa, size, AccessType::Fetch) {
                    if let Some(value) = direct_read(direct, pa, size) {
                        return Ok(value);
                    }
                }
            }
        }
        phys_read_mem_checked(self.bus, self.initiator, state, pa, size)
    }

    fn load(&mut self, state: &mut ArchState, va: u64, size: usize) -> Result<u64, PageFault> {
        if let Some(direct) = self.direct {
            if self.mttcg.is_none() && Self::direct_access_shape(va, size) {
                self.sync_direct_epoch(state);
                let pa = translate_mem(
                    state,
                    self.bus,
                    self.initiator,
                    va,
                    AccessType::Load,
                    size as u64,
                )?;
                if self.direct_host_ready(state, direct, va, pa, size, AccessType::Load) {
                    if let Some(value) = direct_read(direct, pa, size) {
                        return Ok(value);
                    }
                }
                return phys_read_mem_checked(self.bus, self.initiator, state, pa, size)
                    .map_err(|_| PageFault::access_fault(AccessType::Load, va));
            }
        }
        let segments = self.translate_segments(state, va, AccessType::Load, size as u64)?;
        read_segments_mem(self.bus, self.initiator, state, &segments)
            .map_err(|_| PageFault::access_fault(AccessType::Load, va))
    }

    fn store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), PageFault> {
        if let Some(direct) = self.direct {
            if self.mttcg.is_none() && Self::direct_access_shape(va, size) {
                self.sync_direct_epoch(state);
                let pa = translate_mem(
                    state,
                    self.bus,
                    self.initiator,
                    va,
                    AccessType::Store,
                    size as u64,
                )?;
                if self.direct_host_ready(state, direct, va, pa, size, AccessType::Store)
                    && direct_write(direct, pa, size, value)
                {
                    clear_reservation_overlap(state, pa, size as u64);
                    return Ok(());
                }
                let result =
                    phys_write_mem_checked(self.bus, self.initiator, state, pa, size, value)
                        .map_err(|_| PageFault::access_fault(AccessType::Store, va));
                clear_reservation_overlap(state, pa, size as u64);
                return result;
            }
        }
        let segments = self.translate_segments(state, va, AccessType::Store, size as u64)?;
        write_segments_reserved(
            self.bus,
            self.initiator,
            state,
            self.mttcg,
            &segments,
            value,
        )
        .map_err(|_| PageFault::access_fault(AccessType::Store, va))
    }

    fn amo(&mut self, state: &mut ArchState, funct5: u8, funct3: u8, rd: u8, src2: u64, pa: u64) {
        let _ = self.amo_checked(state, funct5, funct3, rd, src2, pa);
    }

    fn amo_checked(
        &mut self,
        state: &mut ArchState,
        funct5: u8,
        funct3: u8,
        rd: u8,
        src2: u64,
        pa: u64,
    ) -> RhetResult<()> {
        let value = amo_checked_value(self, state, funct5, funct3, src2, pa)?;
        state.set_rd(rd, value);
        Ok(())
    }

    fn time(&self, state: &ArchState) -> u64 {
        time_value(state, self.mttcg, self.time_source)
    }

    fn fence_i(&mut self) {
        fence_i_impl(self.mttcg, self.jit);
    }

    fn fence(&mut self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }

    fn invalidate_code(&mut self) {
        invalidate_code_impl(self.jit);
    }

    fn invalidate_code_range(&mut self, start: u64, end: u64) {
        if let Some(jit) = self.jit.as_mut() {
            jit.invalidate_pc_range(start, end);
        }
    }

    fn sfence_page_mask(&mut self, state: &ArchState, va: u64) -> Option<u64> {
        crate::cpu::memory::sfence_page_mask_mem(state, self.bus, self.initiator, va)
    }

    fn note_satp_write(&mut self) {
        *self.satp_writes += 1;
    }

    fn note_misa_write(&mut self, _state: &mut ArchState, misa: u64) {
        if let Some(jit) = self.jit.as_mut() {
            jit.set_misa_extensions(misa);
        }
    }

    fn check_interrupt(&mut self, state: &mut ArchState) {
        let time = self.time(state);
        check_interrupt_state(
            state,
            time,
            self.irq_lines,
            self.stip_line_owned,
            self.ssip_line_owned,
            self.seip_line_owned,
        );
    }
}
