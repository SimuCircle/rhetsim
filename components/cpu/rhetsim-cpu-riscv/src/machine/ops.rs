//! Machine-side implementation of the ISA memory/environment contract.

use crate::engine::jit::JitEngine;
use crate::isa::arch::ArchState;
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{AccessType, PageFault};
use crate::machine::memory::{
    access_world, phys_read_mem, phys_write_mem, read_segments_mem, translate_mem,
    translate_segments_mem, write_segments_mem, AccessSegments,
};
use crate::machine::state::{MemBackend, MttcgContext};
use crate::machine::trap::check_interrupt_state;
use crate::machine::wfi::time_value;
use rhetsim_kit::mem::{access_mask, apply_atomic_op, AtomicOp, MemAccessSize};
use rhetsim_kit::rhetsim_core::irq::IrqLineSource;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(crate) struct MachineOps<'a> {
    pub(crate) backend: &'a mut MemBackend,
    pub(crate) initiator: u32,
    pub(crate) mem_base: u64,
    pub(crate) mttcg: &'a mut Option<MttcgContext>,
    pub(crate) jit: &'a mut Option<JitEngine>,
    pub(crate) time_source: &'a Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    pub(crate) irq_lines: &'a [Option<Arc<dyn IrqLineSource>>],
    pub(crate) stip_line_owned: &'a mut bool,
    pub(crate) ssip_line_owned: &'a mut bool,
    pub(crate) satp_writes: &'a mut u64,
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

impl MachineOps<'_> {
    fn phys_atomic_load(&self, state: &ArchState, addr: u64, size: MemAccessSize) -> u64 {
        let backend: &MemBackend = self.backend;
        match backend {
            MemBackend::Flat { .. } => phys_read_mem(
                backend,
                self.initiator,
                self.mem_base,
                state,
                addr,
                size as usize,
            ),
            MemBackend::Bus { bus } => bus
                .atomic_load(addr, size, self.initiator, access_world(state.priv_mode))
                .unwrap_or(0),
        }
    }

    fn phys_atomic_rmw(
        &mut self,
        state: &ArchState,
        addr: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> u64 {
        if let MemBackend::Bus { bus } = &mut *self.backend {
            return bus
                .atomic_rmw(
                    addr,
                    size,
                    op,
                    src,
                    self.initiator,
                    access_world(state.priv_mode),
                )
                .unwrap_or(0);
        }
        let old = phys_read_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            addr,
            size as usize,
        );
        let new = apply_atomic_op(old, src, size, op);
        phys_write_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            addr,
            size as usize,
            new,
        );
        old
    }

    fn phys_atomic_cas(
        &mut self,
        state: &ArchState,
        addr: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> u64 {
        if let MemBackend::Bus { bus } = &mut *self.backend {
            return bus
                .atomic_cas(
                    addr,
                    size,
                    expected,
                    new,
                    self.initiator,
                    access_world(state.priv_mode),
                )
                .unwrap_or(0);
        }
        let old = phys_read_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            addr,
            size as usize,
        );
        if old == (expected & access_mask(size)) {
            phys_write_mem(
                self.backend,
                self.initiator,
                self.mem_base,
                state,
                addr,
                size as usize,
                new,
            );
        }
        old
    }

    pub(crate) fn translate_segments(
        &mut self,
        state: &mut ArchState,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<AccessSegments, PageFault> {
        translate_segments_mem(
            state,
            self.backend,
            self.initiator,
            self.mem_base,
            va,
            access,
            size,
        )
    }
}

impl MemoryOps for MachineOps<'_> {
    fn translate(
        &mut self,
        state: &mut ArchState,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<u64, PageFault> {
        translate_mem(
            state,
            self.backend,
            self.initiator,
            self.mem_base,
            va,
            access,
            size,
        )
    }

    fn phys_read(&mut self, state: &ArchState, addr: u64, size: usize) -> u64 {
        phys_read_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            addr,
            size,
        )
    }

    fn phys_write(&mut self, state: &ArchState, addr: u64, size: usize, value: u64) {
        phys_write_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            addr,
            size,
            value,
        );
    }

    fn load(&mut self, state: &mut ArchState, va: u64, size: usize) -> Result<u64, PageFault> {
        let segments = self.translate_segments(state, va, AccessType::Load, size as u64)?;
        Ok(read_segments_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            &segments,
        ))
    }

    fn store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), PageFault> {
        let segments = self.translate_segments(state, va, AccessType::Store, size as u64)?;
        write_segments_mem(
            self.backend,
            self.initiator,
            self.mem_base,
            state,
            &segments,
            value,
        );
        Ok(())
    }

    fn amo(&mut self, state: &mut ArchState, funct5: u8, funct3: u8, rd: u8, src2: u64, pa: u64) {
        let is_word = funct3 == 2;

        if let Some(monitor) = self.mttcg.as_ref().map(|ctx| Arc::clone(&ctx.monitor)) {
            let size = if is_word {
                MemAccessSize::U32
            } else {
                MemAccessSize::U64
            };
            let hart = state.csr.mhartid;
            match funct5 {
                0x02 => {
                    // LR: load and register a reservation.
                    let raw = self.phys_atomic_load(state, pa, size);
                    let val = if is_word {
                        raw as i32 as i64 as u64
                    } else {
                        raw
                    };
                    monitor.lock().reserve(hart, pa, size as u8, raw);
                    state.set_rd(rd, val);
                }
                0x03 => {
                    // SC: succeed only if the reservation is still valid and
                    // the compare-exchange matches the value loaded by LR.
                    let mut reservation = monitor.lock();
                    let success = match reservation.check_reservation(hart, pa, size as u8) {
                        Some(expected) => {
                            let old = self.phys_atomic_cas(state, pa, size, expected, src2);
                            if old == expected {
                                reservation.sc_done();
                                true
                            } else {
                                false
                            }
                        }
                        None => false,
                    };
                    reservation.clear(hart);
                    drop(reservation);
                    state.set_rd(rd, if success { 0 } else { 1 });
                }
                _ => {
                    let op = amo_op(funct5);
                    let mut reservation = monitor.lock();
                    let raw_old = self.phys_atomic_rmw(state, pa, size, op, src2);
                    reservation.amo_done();
                    drop(reservation);
                    let old = if is_word {
                        raw_old as i32 as i64 as u64
                    } else {
                        raw_old
                    };
                    state.set_rd(rd, old);
                }
            }
            state.reservation = None;
            return;
        }

        match funct5 {
            0x02 => {
                // LR
                let val = if is_word {
                    phys_read_mem(self.backend, self.initiator, self.mem_base, state, pa, 4) as i32
                        as i64 as u64
                } else {
                    phys_read_mem(self.backend, self.initiator, self.mem_base, state, pa, 8)
                };
                state.set_rd(rd, val);
                state.reservation = Some(pa);
            }
            0x03 => {
                // SC
                if state.reservation == Some(pa) {
                    if is_word {
                        phys_write_mem(
                            self.backend,
                            self.initiator,
                            self.mem_base,
                            state,
                            pa,
                            4,
                            src2,
                        );
                    } else {
                        phys_write_mem(
                            self.backend,
                            self.initiator,
                            self.mem_base,
                            state,
                            pa,
                            8,
                            src2,
                        );
                    }
                    state.set_rd(rd, 0);
                } else {
                    state.set_rd(rd, 1);
                }
                state.reservation = None;
            }
            _ => {
                let (old, new_val) = if is_word {
                    let old =
                        phys_read_mem(self.backend, self.initiator, self.mem_base, state, pa, 4)
                            as i32 as i64 as u64;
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
                    let old =
                        phys_read_mem(self.backend, self.initiator, self.mem_base, state, pa, 8);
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
                if is_word {
                    phys_write_mem(
                        self.backend,
                        self.initiator,
                        self.mem_base,
                        state,
                        pa,
                        4,
                        new_val,
                    );
                } else {
                    phys_write_mem(
                        self.backend,
                        self.initiator,
                        self.mem_base,
                        state,
                        pa,
                        8,
                        new_val,
                    );
                }
                state.set_rd(rd, old);
            }
        }
    }

    fn time(&self, state: &ArchState) -> u64 {
        time_value(state, self.mttcg, self.time_source)
    }

    fn fence_i(&mut self) {
        fence_i_impl(self.mttcg, self.jit);
    }

    fn fence(&mut self) {
        if self.mttcg.is_some() {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
    }

    fn invalidate_code(&mut self) {
        invalidate_code_impl(self.jit);
    }

    fn note_satp_write(&mut self) {
        *self.satp_writes += 1;
    }

    fn check_interrupt(&mut self, state: &mut ArchState) {
        let time = self.time(state);
        check_interrupt_state(
            state,
            time,
            self.irq_lines,
            self.stip_line_owned,
            self.ssip_line_owned,
        );
    }
}
