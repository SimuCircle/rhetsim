//! Physical memory access, MMU translation and PMP checks for RISC-V.

use crate::isa::arch::ArchState;
use crate::isa::csr;
use crate::isa::memory::MemoryOps;
use crate::isa::mmu::{self, AccessType, PageFault};
use crate::isa::pmp;
use crate::isa::profile::RiscvCpuType;
use crate::machine::state::{MemBackend, RiscvCpu};
use rhetsim_kit::diag::trace as trace_cat;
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
        RiscvCpuType::THeadC908 | RiscvCpuType::THeadC908Full | RiscvCpuType::THeadC908V => {
            0x1F << 59
        }
        _ => 0,
    }
}

pub(crate) fn phys_read_mem(
    backend: &MemBackend,
    initiator: u32,
    mem_base: u64,
    state: &ArchState,
    addr: u64,
    size: usize,
) -> u64 {
    match backend {
        MemBackend::Flat {
            memory, uart_addr, ..
        } => {
            if *uart_addr != 0 && addr == *uart_addr + 5 {
                return 0x60;
            }
            let mem_end = mem_base + memory.len() as u64;
            if addr >= mem_base && addr < mem_end {
                let off = (addr - mem_base) as usize;
                let end = (off + size).min(memory.len());
                let mut val = 0u64;
                for i in 0..(end - off) {
                    val |= (memory[off + i] as u64) << (i * 8);
                }
                val
            } else {
                0
            }
        }
        MemBackend::Bus { bus } => {
            let access_size = match size {
                1 => MemAccessSize::U8,
                2 => MemAccessSize::U16,
                4 => MemAccessSize::U32,
                8 => MemAccessSize::U64,
                _ => MemAccessSize::U8,
            };
            match bus.read(addr, access_size, initiator, access_world(state.priv_mode)) {
                Ok(value) => value,
                Err(_) => {
                    tracing::trace!(
                        target: trace_cat::MMIO,
                        addr = format_args!("0x{addr:X}"),
                        size,
                        "unmapped read"
                    );
                    0
                }
            }
        }
    }
}

pub(crate) fn phys_write_mem(
    backend: &mut MemBackend,
    initiator: u32,
    mem_base: u64,
    state: &ArchState,
    addr: u64,
    size: usize,
    val: u64,
) {
    let world = access_world(state.priv_mode);
    match backend {
        MemBackend::Flat {
            memory,
            uart_output,
            uart_addr,
        } => {
            if *uart_addr != 0 && addr == *uart_addr {
                uart_output.push(val as u8);
                return;
            }
            let mem_end = mem_base + memory.len() as u64;
            if addr >= mem_base && addr < mem_end {
                let off = (addr - mem_base) as usize;
                let end = (off + size).min(memory.len());
                for i in 0..(end - off) {
                    memory[off + i] = (val >> (i * 8)) as u8;
                }
            }
        }
        MemBackend::Bus { bus } => {
            let access_size = match size {
                1 => MemAccessSize::U8,
                2 => MemAccessSize::U16,
                4 => MemAccessSize::U32,
                8 => MemAccessSize::U64,
                _ => MemAccessSize::U8,
            };
            if bus.write(addr, access_size, val, initiator, world).is_err() {
                tracing::trace!(
                    target: trace_cat::MMIO,
                    addr = format_args!("0x{addr:X}"),
                    size,
                    val = format_args!("0x{val:X}"),
                    "unmapped write"
                );
            }
        }
    }
}

fn translate_walk_mem(
    state: &ArchState,
    backend: &MemBackend,
    initiator: u32,
    mem_base: u64,
    va: u64,
    access: AccessType,
    priv_mode: u8,
) -> Result<(u64, u8), PageFault> {
    mmu::translate_sv39_perms(
        va,
        state.csr.satp,
        access,
        priv_mode,
        state.csr.mstatus,
        pte_attr_mask(state),
        &|addr| phys_read_mem(backend, initiator, mem_base, state, addr, 8),
    )
}

pub(crate) fn translate_mem(
    state: &mut ArchState,
    backend: &MemBackend,
    initiator: u32,
    mem_base: u64,
    va: u64,
    access: AccessType,
    size: u64,
) -> Result<u64, PageFault> {
    let priv_mode = state.effective_priv(access);
    let mode = (state.csr.satp >> 60) & 0xF;
    let pa = if mode == 0 || priv_mode == csr::PRV_M {
        va
    } else if let Some(pa) = state.tlb.lookup(va, access, priv_mode, state.csr.mstatus) {
        pa
    } else {
        let (pa, page_perm) =
            translate_walk_mem(state, backend, initiator, mem_base, va, access, priv_mode)?;
        state.tlb.fill(va, pa, access, page_perm);
        pa
    };
    if !pmp::check(&state.csr, priv_mode, pa, size, access) {
        return Err(PageFault::access_fault(access, va));
    }
    Ok(pa)
}

pub(crate) fn translate_segments_mem(
    state: &mut ArchState,
    backend: &MemBackend,
    initiator: u32,
    mem_base: u64,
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
    let first_pa = translate_mem(state, backend, initiator, mem_base, va, access, first_len)?;
    segments.push(AccessSegment {
        pa: first_pa,
        len: first_len,
    });
    let remaining = size - first_len;
    if remaining > 0 {
        let second_va = va.wrapping_add(first_len);
        let second_pa = translate_mem(
            state, backend, initiator, mem_base, second_va, access, remaining,
        )?;
        segments.push(AccessSegment {
            pa: second_pa,
            len: remaining,
        });
    }
    Ok(segments)
}

fn read_physical_segment_mem(
    backend: &MemBackend,
    initiator: u32,
    mem_base: u64,
    state: &ArchState,
    mut pa: u64,
    mut len: u64,
) -> u64 {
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
        let part = phys_read_mem(backend, initiator, mem_base, state, pa, chunk as usize) & mask;
        value |= part.wrapping_shl(shift);
        pa = pa.wrapping_add(chunk);
        len -= chunk;
        if len == 0 {
            break;
        }
        shift += (chunk * 8) as u32;
    }
    value
}

fn write_physical_segment_mem(
    backend: &mut MemBackend,
    initiator: u32,
    mem_base: u64,
    state: &ArchState,
    mut pa: u64,
    mut len: u64,
    mut value: u64,
) {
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
        phys_write_mem(
            backend,
            initiator,
            mem_base,
            state,
            pa,
            chunk as usize,
            value,
        );
        pa = pa.wrapping_add(chunk);
        len -= chunk;
        if len == 0 {
            break;
        }
        value >>= (chunk * 8) as u32;
    }
}

pub(crate) fn read_segments_mem(
    backend: &MemBackend,
    initiator: u32,
    mem_base: u64,
    state: &ArchState,
    segments: &AccessSegments,
) -> u64 {
    let mut value = 0u64;
    let mut shift = 0u32;
    for segment in segments.iter() {
        let part =
            read_physical_segment_mem(backend, initiator, mem_base, state, segment.pa, segment.len);
        value |= part.wrapping_shl(shift);
        shift += (segment.len * 8) as u32;
    }
    value
}

pub(crate) fn write_segments_mem(
    backend: &mut MemBackend,
    initiator: u32,
    mem_base: u64,
    state: &ArchState,
    segments: &AccessSegments,
    value: u64,
) {
    let mut shift = 0u32;
    for segment in segments.iter() {
        let part = if shift >= 64 {
            0
        } else {
            value.wrapping_shr(shift)
        };
        write_physical_segment_mem(
            backend,
            initiator,
            mem_base,
            state,
            segment.pa,
            segment.len,
            part,
        );
        shift += (segment.len * 8) as u32;
    }
}

impl RiscvCpu {
    // ── Physical memory access (no MMU translation) ───────────

    pub fn phys_read(&self, addr: u64, size: usize) -> u64 {
        phys_read_mem(
            &self.backend,
            self.initiator,
            self.mem_base,
            &self.arch,
            addr,
            size,
        )
    }

    pub fn phys_write(&mut self, addr: u64, size: usize, val: u64) {
        phys_write_mem(
            &mut self.backend,
            self.initiator,
            self.mem_base,
            &self.arch,
            addr,
            size,
            val,
        );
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

    pub(crate) fn read_segments(&self, segments: &AccessSegments) -> u64 {
        read_segments_mem(
            &self.backend,
            self.initiator,
            self.mem_base,
            &self.arch,
            segments,
        )
    }

    pub(crate) fn write_segments(&mut self, segments: &AccessSegments, value: u64) {
        write_segments_mem(
            &mut self.backend,
            self.initiator,
            self.mem_base,
            &self.arch,
            segments,
            value,
        );
    }
}
