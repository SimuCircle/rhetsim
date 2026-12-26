//! Physical memory access, MMU translation and PMP checks for RISC-V.

use crate::cpu::state::{MttcgContext, RiscvCpu};
use crate::isa::arch::ArchState;
use crate::isa::csr;
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{self, AccessType, PageFault};
use crate::isa::pmp;
use crate::isa::profile::RiscvCpuType;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::diag::trace as trace_cat;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::security::SecurityWorld;

/// Security world derived from the current privilege (SEC-DEC-A:
/// M -> Secure, S/U -> Normal).
pub(crate) fn access_world(priv_mode: u8) -> SecurityWorld {
    if priv_mode == csr::PRV_M {
        SecurityWorld::Secure
    } else {
        SecurityWorld::Normal
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct AccessSegment {
    pub(crate) pa: u64,
    pub(crate) len: u64,
}

pub(crate) struct AccessSegments {
    segments: [AccessSegment; 2],
    count: usize,
}

impl AccessSegments {
    fn new() -> Self {
        Self {
            segments: [AccessSegment::default(); 2],
            count: 0,
        }
    }

    fn push(&mut self, segment: AccessSegment) {
        self.segments[self.count] = segment;
        self.count += 1;
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn first_pa(&self) -> Option<u64> {
        (self.count > 0).then_some(self.segments[0].pa)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = AccessSegment> + '_ {
        self.segments[..self.count].iter().copied()
    }
}

fn pte_attr_mask(state: &ArchState) -> u64 {
    match state.cpu_type {
        RiscvCpuType::C908 | RiscvCpuType::C908V => 0x1F << 59,
        _ => 0,
    }
}

fn access_size(size: usize) -> MemAccessSize {
    match size {
        1 => MemAccessSize::U8,
        2 => MemAccessSize::U16,
        4 => MemAccessSize::U32,
        8 => MemAccessSize::U64,
        _ => MemAccessSize::U8,
    }
}

pub(crate) fn phys_read_mem_checked(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    addr: u64,
    size: usize,
) -> RhetResult<u64> {
    bus.read(
        addr,
        access_size(size),
        initiator,
        access_world(state.priv_mode),
    )
    .inspect_err(|error| {
        tracing::trace!(
            target: trace_cat::MMIO,
            addr = format_args!("0x{addr:X}"),
            size,
            error = %error,
            "failed physical read"
        );
    })
}

pub(crate) fn phys_write_mem_checked(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    addr: u64,
    size: usize,
    val: u64,
) -> RhetResult<()> {
    bus.write(
        addr,
        access_size(size),
        val,
        initiator,
        access_world(state.priv_mode),
    )
    .inspect_err(|error| {
        tracing::trace!(
            target: trace_cat::MMIO,
            addr = format_args!("0x{addr:X}"),
            size,
            val = format_args!("0x{val:X}"),
            error = %error,
            "failed physical write"
        );
    })
}

pub(crate) fn phys_read_mem(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    addr: u64,
    size: usize,
) -> u64 {
    phys_read_mem_checked(bus, initiator, state, addr, size).unwrap_or(0)
}

pub(crate) fn phys_write_mem(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    addr: u64,
    size: usize,
    val: u64,
) {
    let _ = phys_write_mem_checked(bus, initiator, state, addr, size, val);
}

fn translate_walk_mem(
    state: &ArchState,
    bus: &MemBus,
    initiator: u32,
    va: u64,
    access: AccessType,
    priv_mode: u8,
) -> Result<(u64, u8, u64), PageFault> {
    mmu::translate_sv39_perms_checked(
        va,
        state.csr.satp,
        access,
        priv_mode,
        state.csr.mstatus,
        pte_attr_mask(state),
        &|addr| {
            // Implicit page-table reads are S-mode loads for PMP purposes;
            // deny reads of PMP-hidden memory before touching the bus.
            if !pmp::check(&state.csr, csr::PRV_S, addr, 8, AccessType::Load) {
                return Err(PageFault::access_fault(access, va));
            }
            phys_read_mem_checked(bus, initiator, state, addr, 8)
                .map_err(|_| PageFault::access_fault(access, va))
        },
    )
}

/// Leaf page-size mask for `va` in the current address space, ignoring
/// permissions. Returns `None` when translation is bare/M-mode or the walk
/// cannot resolve a leaf PTE.
pub(crate) fn sfence_page_mask_mem(
    state: &ArchState,
    bus: &MemBus,
    initiator: u32,
    va: u64,
) -> Option<u64> {
    let mode = (state.csr.satp >> 60) & 0xF;
    if mode != 8 || state.effective_priv(AccessType::Load) == csr::PRV_M {
        return None;
    }
    mmu::sv39_leaf_mask(va, state.csr.satp, pte_attr_mask(state), &|addr| {
        if !pmp::check(&state.csr, csr::PRV_S, addr, 8, AccessType::Load) {
            return Err(PageFault::access_fault(AccessType::Load, va));
        }
        phys_read_mem_checked(bus, initiator, state, addr, 8)
            .map_err(|_| PageFault::access_fault(AccessType::Load, va))
    })
}

pub(crate) fn translate_mem(
    state: &mut ArchState,
    bus: &MemBus,
    initiator: u32,
    va: u64,
    access: AccessType,
    size: u64,
) -> Result<u64, PageFault> {
    let priv_mode = state.effective_priv(access);
    let mode = (state.csr.satp >> 60) & 0xF;
    if !matches!(priv_mode, csr::PRV_U | csr::PRV_S | csr::PRV_M) {
        return Err(PageFault::new(access, va));
    }
    if mode != 0 && mode != 8 {
        return Err(PageFault::new(access, va));
    }
    if mode == 8 && priv_mode != csr::PRV_M && !mmu::canonical_sv39(va) {
        return Err(PageFault::new(access, va));
    }
    let pa = if mode == 0 || priv_mode == csr::PRV_M {
        va
    } else if let Some(pa) = state.tlb.lookup(va, access, priv_mode, state.csr.mstatus) {
        pa
    } else {
        let (pa, page_perm, page_mask) =
            translate_walk_mem(state, bus, initiator, va, access, priv_mode)?;
        state.tlb.fill(va, pa, access, page_perm, page_mask);
        pa
    };
    if !pmp::check(&state.csr, priv_mode, pa, size, access) {
        return Err(PageFault::access_fault(access, va));
    }
    Ok(pa)
}

pub(crate) fn translate_segments_mem(
    state: &mut ArchState,
    bus: &MemBus,
    initiator: u32,
    va: u64,
    access: AccessType,
    size: u64,
) -> Result<AccessSegments, PageFault> {
    let mut segments = AccessSegments::new();
    if size == 0 {
        return Ok(segments);
    }
    let page_size = mmu::PAGESIZE;
    let offset = va & (page_size - 1);
    let first_len = size.min(page_size - offset);
    let first_pa = translate_mem(state, bus, initiator, va, access, first_len)?;
    segments.push(AccessSegment {
        pa: first_pa,
        len: first_len,
    });
    let remaining = size - first_len;
    if remaining > 0 {
        let second_va = va.wrapping_add(first_len);
        let second_pa = translate_mem(state, bus, initiator, second_va, access, remaining)?;
        segments.push(AccessSegment {
            pa: second_pa,
            len: remaining,
        });
    }
    Ok(segments)
}

fn read_physical_segment_mem(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    mut pa: u64,
    mut len: u64,
) -> RhetResult<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while len > 0 {
        let chunk = if len >= 8 {
            8
        } else if len >= 4 {
            4
        } else if len >= 2 {
            2
        } else {
            1
        };
        let mask = if chunk == 8 {
            u64::MAX
        } else {
            (1u64 << (chunk * 8)) - 1
        };
        let part = phys_read_mem_checked(bus, initiator, state, pa, chunk as usize)? & mask;
        value |= part.wrapping_shl(shift);
        pa = pa.wrapping_add(chunk);
        len -= chunk;
        if len == 0 {
            break;
        }
        shift += (chunk * 8) as u32;
    }
    Ok(value)
}

fn write_physical_segment_mem(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    mut pa: u64,
    mut len: u64,
    mut value: u64,
) -> RhetResult<()> {
    while len > 0 {
        let chunk = if len >= 8 {
            8
        } else if len >= 4 {
            4
        } else if len >= 2 {
            2
        } else {
            1
        };
        phys_write_mem_checked(bus, initiator, state, pa, chunk as usize, value)?;
        pa = pa.wrapping_add(chunk);
        len -= chunk;
        if len == 0 {
            break;
        }
        value >>= (chunk * 8) as u32;
    }
    Ok(())
}

/// Invalidate a local LR reservation whose address range overlaps a store.
pub(crate) fn clear_reservation_overlap(state: &mut ArchState, pa: u64, len: u64) {
    if let Some(res) = state.reservation {
        let res_end = res.pa.saturating_add(u64::from(res.size));
        let end = pa.saturating_add(len);
        if pa < res_end && res.pa < end {
            state.reservation = None;
        }
    }
}

/// Write translated segments and update LR/SC state. Under MTTCG the guest
/// store is serialized with AMO/SC through the shared atomic monitor and bumps
/// its reservation epoch.
pub(crate) fn write_segments_reserved(
    bus: &MemBus,
    initiator: u32,
    state: &mut ArchState,
    mttcg: &Option<MttcgContext>,
    segments: &AccessSegments,
    value: u64,
) -> RhetResult<()> {
    if let Some(ctx) = mttcg {
        let mut monitor = ctx.monitor.lock();
        let result = write_segments_mem(bus, initiator, state, segments, value);
        // A cross-page store can commit an earlier segment before a later
        // segment faults. Always invalidate local LR state and bump the shared
        // store epoch so other harts cannot accept a stale SC on that range.
        for segment in segments.iter() {
            clear_reservation_overlap(state, segment.pa, segment.len);
        }
        monitor.store_done();
        result?;
    } else {
        let result = write_segments_mem(bus, initiator, state, segments, value);
        for segment in segments.iter() {
            clear_reservation_overlap(state, segment.pa, segment.len);
        }
        result?;
    }
    Ok(())
}

pub(crate) fn read_segments_mem(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    segments: &AccessSegments,
) -> RhetResult<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for segment in segments.iter() {
        let part = read_physical_segment_mem(bus, initiator, state, segment.pa, segment.len)?;
        value |= part.wrapping_shl(shift);
        shift += (segment.len * 8) as u32;
    }
    Ok(value)
}

pub(crate) fn write_segments_mem(
    bus: &MemBus,
    initiator: u32,
    state: &ArchState,
    segments: &AccessSegments,
    value: u64,
) -> RhetResult<()> {
    let mut shift = 0u32;
    for segment in segments.iter() {
        let part = if shift >= 64 {
            0
        } else {
            value.wrapping_shr(shift)
        };
        write_physical_segment_mem(bus, initiator, state, segment.pa, segment.len, part)?;
        shift += (segment.len * 8) as u32;
    }
    Ok(())
}

impl RiscvCpu {
    // ── Physical memory access (no MMU translation) ───────────

    pub fn phys_read(&self, addr: u64, size: usize) -> u64 {
        phys_read_mem(&self.bus, self.initiator, &self.arch, addr, size)
    }

    pub fn phys_write(&mut self, addr: u64, size: usize, val: u64) {
        phys_write_mem(&self.bus, self.initiator, &self.arch, addr, size, val);
    }

    pub(crate) fn phys_read_checked(&self, addr: u64, size: usize) -> RhetResult<u64> {
        phys_read_mem_checked(&self.bus, self.initiator, &self.arch, addr, size)
    }

    /// Translate a virtual address and enforce PMP on the resulting
    /// physical range.
    pub(crate) fn translate(
        &mut self,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<u64, PageFault> {
        let (arch, mut ops) = self.split_for_isa();
        ops.translate(arch, va, access, size)
    }

    /// Translate an access into one or two page-bounded physical segments,
    /// validating translation and PMP for every segment before any data
    /// access occurs.
    pub(crate) fn translate_segments(
        &mut self,
        va: u64,
        access: AccessType,
        size: u64,
    ) -> Result<AccessSegments, PageFault> {
        let (arch, mut ops) = self.split_for_isa();
        ops.translate_segments(arch, va, access, size)
    }

    pub(crate) fn read_segments(&self, segments: &AccessSegments) -> RhetResult<u64> {
        read_segments_mem(&self.bus, self.initiator, &self.arch, segments)
    }

    pub(crate) fn write_segments_reserved(
        &mut self,
        segments: &AccessSegments,
        value: u64,
    ) -> RhetResult<()> {
        let Self {
            bus,
            initiator,
            arch,
            mttcg,
            ..
        } = self;
        write_segments_reserved(bus, *initiator, arch, mttcg, segments, value)
    }
}
