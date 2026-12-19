//! Physical memory access, MMU translation and PMP checks for RISC-V.

use crate::csr;
use crate::isa::mmu;
use crate::isa::pmp;
use crate::isa::profile::RiscvCpuType;
use crate::machine::state::{MemBackend, RiscvCpu};
use rhetsim_kit::diag::trace as trace_cat;
use rhetsim_kit::mem::{access_mask, apply_atomic_op, AtomicOp, MemAccessSize};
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

impl RiscvCpu {
    pub(crate) fn flush_fast_tlb(&mut self) {
        for e in self.read_fast_tlb.iter_mut() {
            e.tag = u64::MAX;
        }
        for e in self.write_fast_tlb.iter_mut() {
            e.tag = u64::MAX;
        }
    }

    // ── Physical memory access (no MMU translation) ───────────

    pub fn phys_read(&self, addr: u64, size: usize) -> u64 {
        match &self.backend {
            MemBackend::Flat {
                memory, uart_addr, ..
            } => {
                if *uart_addr != 0 && addr == *uart_addr + 5 {
                    return 0x60;
                }
                let mem_end = self.mem_base + memory.len() as u64;
                if addr >= self.mem_base && addr < mem_end {
                    let off = (addr - self.mem_base) as usize;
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
                match bus.read(
                    addr,
                    access_size,
                    self.initiator,
                    access_world(self.priv_mode),
                ) {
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

    pub fn phys_write(&mut self, addr: u64, size: usize, val: u64) {
        match &mut self.backend {
            MemBackend::Flat {
                memory,
                uart_output,
                uart_addr,
            } => {
                if *uart_addr != 0 && addr == *uart_addr {
                    uart_output.push(val as u8);
                    return;
                }
                let mem_end = self.mem_base + memory.len() as u64;
                if addr >= self.mem_base && addr < mem_end {
                    let off = (addr - self.mem_base) as usize;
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
                if bus
                    .write(
                        addr,
                        access_size,
                        val,
                        self.initiator,
                        access_world(self.priv_mode),
                    )
                    .is_err()
                {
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

    // ── Atomic physical memory access (MTTCG AMO/LR/SC) ───────

    pub(crate) fn phys_atomic_load(&self, addr: u64, size: MemAccessSize) -> u64 {
        match &self.backend {
            MemBackend::Flat { .. } => self.phys_read(addr, size as usize),
            MemBackend::Bus { bus } => bus
                .atomic_load(addr, size, self.initiator, access_world(self.priv_mode))
                .unwrap_or(0),
        }
    }

    pub(crate) fn phys_atomic_rmw(
        &mut self,
        addr: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> u64 {
        if let MemBackend::Bus { bus } = &self.backend {
            return bus
                .atomic_rmw(
                    addr,
                    size,
                    op,
                    src,
                    self.initiator,
                    access_world(self.priv_mode),
                )
                .unwrap_or(0);
        }
        let old = self.phys_read(addr, size as usize);
        let new = apply_atomic_op(old, src, size, op);
        self.phys_write(addr, size as usize, new);
        old
    }

    pub(crate) fn phys_atomic_cas(
        &mut self,
        addr: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> u64 {
        if let MemBackend::Bus { bus } = &self.backend {
            return bus
                .atomic_cas(
                    addr,
                    size,
                    expected,
                    new,
                    self.initiator,
                    access_world(self.priv_mode),
                )
                .unwrap_or(0);
        }
        let old = self.phys_read(addr, size as usize);
        if old == (expected & access_mask(size)) {
            self.phys_write(addr, size as usize, new);
        }
        old
    }

    // ── Virtual → Physical translation ────────────────────────

    /// Privilege level used for a data access. `mstatus.MPRV` makes M-mode
    /// perform loads and stores as the mode recorded in `MPP`.
    pub(crate) fn effective_priv(&self, access: mmu::AccessType) -> u8 {
        if !matches!(access, mmu::AccessType::Fetch)
            && self.priv_mode == csr::PRV_M
            && self.csr.mstatus & csr::MSTATUS_MPRV != 0
        {
            ((self.csr.mstatus & csr::MSTATUS_MPP_MASK) >> 11) as u8
        } else {
            self.priv_mode
        }
    }

    /// Implementation-specific PTE attribute bits (T-Head C908 uses 59-63).
    fn pte_attr_mask(&self) -> u64 {
        match self.cpu_type {
            RiscvCpuType::THeadC908 | RiscvCpuType::THeadC908Full | RiscvCpuType::THeadC908V => {
                0x1F << 59
            }
            _ => 0,
        }
    }

    fn translate_walk(
        &self,
        va: u64,
        access: mmu::AccessType,
        priv_mode: u8,
    ) -> Result<(u64, u8), mmu::PageFault> {
        mmu::translate_sv39_perms(
            va,
            self.csr.satp,
            access,
            priv_mode,
            self.csr.mstatus,
            self.pte_attr_mask(),
            &|addr| self.phys_read(addr, 8),
        )
    }

    /// Translate a virtual address and enforce PMP on the resulting
    /// physical range.
    pub(crate) fn translate(
        &mut self,
        va: u64,
        access: mmu::AccessType,
        size: u64,
    ) -> Result<u64, mmu::PageFault> {
        let priv_mode = self.effective_priv(access);
        let mode = (self.csr.satp >> 60) & 0xF;
        let pa = if mode == 0 || priv_mode == csr::PRV_M {
            va
        } else if let Some(pa) = self.tlb.lookup(va, access, priv_mode, self.csr.mstatus) {
            pa
        } else {
            let (pa, page_perm) = self.translate_walk(va, access, priv_mode)?;
            self.tlb.fill(va, pa, access, page_perm);
            pa
        };
        if !pmp::check(&self.csr, priv_mode, pa, size, access) {
            return Err(mmu::PageFault::access_fault(access, va));
        }
        Ok(pa)
    }

    /// Translate an access into one or two page-bounded physical segments,
    /// validating translation and PMP for every segment before any data
    /// access occurs.
    pub(crate) fn translate_segments(
        &mut self,
        va: u64,
        access: mmu::AccessType,
        size: u64,
    ) -> Result<AccessSegments, mmu::PageFault> {
        let mut segments = AccessSegments::new();
        if size == 0 {
            return Ok(segments);
        }
        let page_size = mmu::PAGESIZE;
        let offset = va & (page_size - 1);
        let first_len = size.min(page_size - offset);
        let first_pa = self.translate(va, access, first_len)?;
        segments.push(AccessSegment {
            pa: first_pa,
            len: first_len,
        });
        let remaining = size - first_len;
        if remaining > 0 {
            let second_va = va.wrapping_add(first_len);
            let second_pa = self.translate(second_va, access, remaining)?;
            segments.push(AccessSegment {
                pa: second_pa,
                len: remaining,
            });
        }
        Ok(segments)
    }

    fn read_physical_segment(&self, mut pa: u64, mut len: u64) -> u64 {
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
            let part = self.phys_read(pa, chunk as usize) & mask;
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

    fn write_physical_segment(&mut self, mut pa: u64, mut len: u64, mut value: u64) {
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
            self.phys_write(pa, chunk as usize, value);
            pa = pa.wrapping_add(chunk);
            len -= chunk;
            if len == 0 {
                break;
            }
            value >>= (chunk * 8) as u32;
        }
    }

    pub(crate) fn read_segments(&self, segments: &AccessSegments) -> u64 {
        let mut value = 0u64;
        let mut shift = 0u32;
        for segment in segments.iter() {
            let part = self.read_physical_segment(segment.pa, segment.len);
            value |= part.wrapping_shl(shift);
            shift += (segment.len * 8) as u32;
        }
        value
    }

    pub(crate) fn write_segments(&mut self, segments: &AccessSegments, value: u64) {
        let mut shift = 0u32;
        for segment in segments.iter() {
            let part = if shift >= 64 {
                0
            } else {
                value.wrapping_shr(shift)
            };
            self.write_physical_segment(segment.pa, segment.len, part);
            shift += (segment.len * 8) as u32;
        }
    }

    pub(crate) fn load_translated(&mut self, va: u64, size: usize) -> Result<u64, mmu::PageFault> {
        let segments = self.translate_segments(va, mmu::AccessType::Load, size as u64)?;
        Ok(self.read_segments(&segments))
    }

    pub(crate) fn store_translated(
        &mut self,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), mmu::PageFault> {
        let segments = self.translate_segments(va, mmu::AccessType::Store, size as u64)?;
        self.write_segments(&segments, value);
        Ok(())
    }
}
