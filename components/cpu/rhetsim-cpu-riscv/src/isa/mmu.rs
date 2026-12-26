//! RISC-V Sv39 page table walk

pub const PTE_V: u64 = 1 << 0;
pub const PTE_R: u64 = 1 << 1;
pub const PTE_W: u64 = 1 << 2;
pub const PTE_X: u64 = 1 << 3;
const PTE_U: u64 = 1 << 4;
pub const PTE_A: u64 = 1 << 6;
pub const PTE_D: u64 = 1 << 7;
/// Svnapot: NAPOT-contiguous mapping bit.
pub const PTE_N: u64 = 1 << 63;

const LEVELS: usize = 3;
pub const PTESIZE: u64 = 8;
pub const PAGESIZE: u64 = 4096;

const MSTATUS_SUM: u64 = 1 << 18;
const MSTATUS_MXR: u64 = 1 << 19;

const PERM_U: u8 = 1 << 0;
const PERM_R: u8 = 1 << 1;
const PERM_W: u8 = 1 << 2;
const PERM_X: u8 = 1 << 3;

#[derive(Debug, Clone, Copy)]
pub enum AccessType {
    Fetch,
    Load,
    Store,
}

#[derive(Debug, Clone, Copy)]
pub struct PageFault {
    pub cause: u64,
    pub tval: u64,
}

impl PageFault {
    pub(crate) fn new(access: AccessType, va: u64) -> Self {
        let cause = match access {
            AccessType::Fetch => 12,
            AccessType::Load => 13,
            AccessType::Store => 15,
        };
        Self { cause, tval: va }
    }

    /// Physical access fault (PMP denial): cause 1/5/7.
    pub fn access_fault(access: AccessType, va: u64) -> Self {
        let cause = match access {
            AccessType::Fetch => 1,
            AccessType::Load => 5,
            AccessType::Store => 7,
        };
        Self { cause, tval: va }
    }
}

/// Translate a virtual address with Sv39.
///
/// `pte_attr_mask` clears implementation-specific attribute bits before the
/// architectural PTE fields are interpreted. T-Head C908 uses PTE bits 59-63
/// for cache/security attributes (including bit 63, which is Svnapot's N bit
/// on standard cores), so the T-Head profiles pass them in this mask.
pub fn translate_sv39(
    va: u64,
    satp: u64,
    access: AccessType,
    priv_mode: u8,
    mstatus: u64,
    pte_attr_mask: u64,
    phys_read_u64: &dyn Fn(u64) -> u64,
) -> Result<u64, PageFault> {
    translate_sv39_perms(
        va,
        satp,
        access,
        priv_mode,
        mstatus,
        pte_attr_mask,
        phys_read_u64,
    )
    .map(|(pa, _)| pa)
}

/// Translate a virtual address and return the leaf permission bits for
/// caching in the TLB.
pub(crate) fn translate_sv39_perms(
    va: u64,
    satp: u64,
    access: AccessType,
    priv_mode: u8,
    mstatus: u64,
    pte_attr_mask: u64,
    phys_read_u64: &dyn Fn(u64) -> u64,
) -> Result<(u64, u8), PageFault> {
    translate_sv39_perms_checked(
        va,
        satp,
        access,
        priv_mode,
        mstatus,
        pte_attr_mask,
        &|addr| Ok(phys_read_u64(addr)),
    )
    .map(|(pa, perm, _)| (pa, perm))
}

/// True when `va` is a canonical Sv39 virtual address (bits 63:39 equal
/// bit 38). Non-canonical addresses must raise a page fault instead of
/// aliasing the sign-extended low 39 bits.
pub fn canonical_sv39(va: u64) -> bool {
    let upper = va >> 39;
    if (va >> 38) & 1 == 0 {
        upper == 0
    } else {
        upper == (1u64 << 25) - 1
    }
}

/// Fallible page-table walk; a bus error while reading a PTE propagates as a
/// guest access fault instead of being treated as a zero PTE.
pub(crate) fn translate_sv39_perms_checked(
    va: u64,
    satp: u64,
    access: AccessType,
    priv_mode: u8,
    mstatus: u64,
    pte_attr_mask: u64,
    phys_read_u64: &dyn Fn(u64) -> Result<u64, PageFault>,
) -> Result<(u64, u8, u64), PageFault> {
    if !matches!(priv_mode, 0 | 1 | 3) {
        return Err(PageFault::new(access, va));
    }
    let mode = (satp >> 60) & 0xF;
    if mode != 0 && mode != 8 {
        return Err(PageFault::new(access, va));
    }
    if mode == 0 || priv_mode == 3 {
        return Ok((va, PERM_R | PERM_W | PERM_X, u64::MAX));
    }
    if !canonical_sv39(va) {
        return Err(PageFault::new(access, va));
    }

    let root_ppn = satp & 0x0FFF_FFFF_FFFF;
    let vpn = [(va >> 12) & 0x1FF, (va >> 21) & 0x1FF, (va >> 30) & 0x1FF];
    let page_offset = va & 0xFFF;

    let mut a = root_ppn * PAGESIZE;

    for level in (0..LEVELS).rev() {
        let pte_addr = a + vpn[level] * PTESIZE;
        let pte = phys_read_u64(pte_addr)? & !pte_attr_mask;

        if pte & PTE_V == 0 || (pte & PTE_R == 0 && pte & PTE_W != 0) {
            return Err(PageFault::new(access, va));
        }

        if pte & PTE_R != 0 || pte & PTE_X != 0 {
            let ppn = (pte >> 10) & 0x0FFF_FFFF_FFFF;

            for l in 0..level {
                if (ppn >> (l * 9)) & 0x1FF != 0 {
                    return Err(PageFault::new(access, va));
                }
            }

            check_perm(pte, access, priv_mode, mstatus, va)?;

            if pte & PTE_A == 0 {
                return Err(PageFault::new(access, va));
            }
            if matches!(access, AccessType::Store) && pte & PTE_D == 0 {
                return Err(PageFault::new(access, va));
            }

            let page_perm = perm_bits(pte);
            if pte & PTE_N != 0 {
                // Only the standardized 64 KiB NAPOT encoding is accepted.
                if level != 0 {
                    return Err(PageFault::new(access, va));
                }
                let napot_bits = ppn.trailing_zeros() + 1;
                if napot_bits != 4 {
                    return Err(PageFault::new(access, va));
                }
                let ppn = (ppn & !0xF) | ((va >> 12) & 0xF);
                return Ok(((ppn << 12) | page_offset, page_perm, 0xFFFF));
            }

            // Preserve the full 44-bit PPN (not just PPN[26:0]) and merge
            // the lower VPN bits for superpages.
            let page_mask = (1u64 << (12 + level * 9)) - 1;
            let pa = (ppn << 12) | (va & page_mask);
            return Ok((pa, page_perm, page_mask));
        }

        // Non-leaf: descend
        let ppn = (pte >> 10) & 0x0FFF_FFFF_FFFF;
        a = ppn * PAGESIZE;
    }

    Err(PageFault::new(access, va))
}

/// Page-size mask covering the leaf PTE for `va`, ignoring access
/// permissions. Used by SFENCE.VMA to invalidate only translated blocks whose
/// code page lies in the flushed translation granule.
pub(crate) fn sv39_leaf_mask(
    va: u64,
    satp: u64,
    pte_attr_mask: u64,
    phys_read_u64: &dyn Fn(u64) -> Result<u64, PageFault>,
) -> Option<u64> {
    let mode = (satp >> 60) & 0xF;
    if mode != 8 || !canonical_sv39(va) {
        return None;
    }
    let root_ppn = satp & 0x0FFF_FFFF_FFFF;
    let vpn = [(va >> 12) & 0x1FF, (va >> 21) & 0x1FF, (va >> 30) & 0x1FF];
    let mut a = root_ppn * PAGESIZE;
    for level in (0..LEVELS).rev() {
        let pte_addr = a + vpn[level] * PTESIZE;
        let pte = phys_read_u64(pte_addr).ok()? & !pte_attr_mask;
        if pte & PTE_V == 0 || (pte & PTE_R == 0 && pte & PTE_W != 0) {
            return None;
        }
        if pte & PTE_R != 0 || pte & PTE_X != 0 {
            let ppn = (pte >> 10) & 0x0FFF_FFFF_FFFF;
            for l in 0..level {
                if (ppn >> (l * 9)) & 0x1FF != 0 {
                    return None;
                }
            }
            if pte & PTE_N != 0 {
                if level != 0 || ppn.trailing_zeros() + 1 != 4 {
                    return None;
                }
                return Some(0xFFFF);
            }
            return Some((1u64 << (12 + level * 9)) - 1);
        }
        let ppn = (pte >> 10) & 0x0FFF_FFFF_FFFF;
        a = ppn * PAGESIZE;
    }
    None
}

fn perm_bits(pte: u64) -> u8 {
    let mut perm = 0;
    if pte & PTE_U != 0 {
        perm |= PERM_U;
    }
    if pte & PTE_R != 0 {
        perm |= PERM_R;
    }
    if pte & PTE_W != 0 {
        perm |= PERM_W;
    }
    if pte & PTE_X != 0 {
        perm |= PERM_X;
    }
    perm
}

fn check_perm(
    pte: u64,
    access: AccessType,
    priv_mode: u8,
    mstatus: u64,
    va: u64,
) -> Result<(), PageFault> {
    check_perm_bits(perm_bits(pte), access, priv_mode, mstatus, va)
}

fn check_perm_bits(
    perm: u8,
    access: AccessType,
    priv_mode: u8,
    mstatus: u64,
    va: u64,
) -> Result<(), PageFault> {
    if !matches!(priv_mode, 0 | 1 | 3) {
        return Err(PageFault::new(access, va));
    }
    let u_bit = perm & PERM_U != 0;
    let sum = mstatus & MSTATUS_SUM != 0;
    let mxr = mstatus & MSTATUS_MXR != 0;

    if priv_mode == 1 && u_bit && !sum {
        return Err(PageFault::new(access, va));
    }
    if priv_mode == 0 && !u_bit {
        return Err(PageFault::new(access, va));
    }

    match access {
        AccessType::Fetch => {
            if perm & PERM_X == 0 {
                return Err(PageFault::new(access, va));
            }
            if priv_mode == 1 && u_bit {
                return Err(PageFault::new(access, va));
            }
        }
        AccessType::Load => {
            if perm & PERM_R == 0 && !(mxr && perm & PERM_X != 0) {
                return Err(PageFault::new(access, va));
            }
        }
        AccessType::Store => {
            if perm & PERM_W == 0 {
                return Err(PageFault::new(access, va));
            }
        }
    }
    Ok(())
}

const TLB_SIZE: usize = 256;

#[derive(Clone, Copy)]
struct TlbEntry {
    va_page: u64,
    pa_page: u64,
    perm: u8,
    page_perm: u8,
    page_mask: u64,
    valid: bool,
}

impl TlbEntry {
    const fn empty() -> Self {
        Self {
            va_page: 0,
            pa_page: 0,
            perm: 0,
            page_perm: 0,
            page_mask: 0xFFF,
            valid: false,
        }
    }
}

pub struct Tlb {
    entries: [TlbEntry; TLB_SIZE],
}

impl Default for Tlb {
    fn default() -> Self {
        Self::new()
    }
}

impl Tlb {
    pub fn new() -> Self {
        Self {
            entries: [TlbEntry::empty(); TLB_SIZE],
        }
    }

    pub fn flush(&mut self) {
        for e in &mut self.entries {
            e.valid = false;
        }
    }

    pub fn lookup(&self, va: u64, access: AccessType, priv_mode: u8, mstatus: u64) -> Option<u64> {
        let va_page = va >> 12;
        let idx = (va_page as usize) & (TLB_SIZE - 1);
        let e = &self.entries[idx];
        if !e.valid || e.va_page != va_page {
            return None;
        }
        if e.perm & access_mask(access) == 0 {
            return None;
        }
        // SUM/MXR and privilege-dependent permissions are rechecked on every
        // hit so a stale TLB entry cannot bypass a later policy change.
        check_perm_bits(e.page_perm, access, priv_mode, mstatus, va).ok()?;
        Some((e.pa_page << 12) | (va & 0xFFF))
    }

    pub fn fill(&mut self, va: u64, pa: u64, access: AccessType, page_perm: u8, page_mask: u64) {
        let va_page = va >> 12;
        let pa_page = pa >> 12;
        let idx = (va_page as usize) & (TLB_SIZE - 1);
        let mask = access_mask(access);
        let e = &mut self.entries[idx];
        if e.valid && e.va_page == va_page {
            e.perm |= mask;
            e.page_perm |= page_perm;
            e.page_mask |= page_mask;
        } else {
            *e = TlbEntry {
                va_page,
                pa_page,
                perm: mask,
                page_perm,
                page_mask,
                valid: true,
            };
        }
    }

    /// Granule mask of any live TLB entry whose leaf translation covers `va`.
    pub fn page_mask_covering(&self, va: u64) -> Option<u64> {
        for e in &self.entries {
            if !e.valid {
                continue;
            }
            let mask = e.page_mask.max(0xFFF);
            let base = (e.va_page << 12) & !mask;
            if (va & !mask) == base {
                return Some(mask);
            }
        }
        None
    }
}

fn access_mask(access: AccessType) -> u8 {
    match access {
        AccessType::Load => 1,
        AccessType::Store => 2,
        AccessType::Fetch => 4,
    }
}

/// Number of entries in the JIT fast-TLB arrays.
pub const FAST_TLB_SIZE: usize = 1024;
/// Bitmask for indexing the JIT fast-TLB arrays.
pub const FAST_TLB_MASK: i64 = (FAST_TLB_SIZE - 1) as i64;

/// Fast-TLB entry permission/world metadata bits.
pub const FAST_TLB_FLAG_READ: u64 = 1 << 0;
pub const FAST_TLB_FLAG_WRITE: u64 = 1 << 1;
pub const FAST_TLB_FLAG_WORLD_NORMAL: u64 = 0;
pub const FAST_TLB_FLAG_WORLD_SECURE: u64 = 1 << 8;
/// The fill path verified PMP permission for the entire page.
pub const FAST_TLB_FLAG_PMP_PAGE: u64 = 1 << 16;
/// Reserved for entries that would target MMIO; direct RAM fills keep it 0.
pub const FAST_TLB_FLAG_MMIO: u64 = 1 << 17;
/// Bit shift of the entry stride (32 bytes) used by generated code.
pub const FAST_TLB_ENTRY_SHIFT: i64 = 5;

/// One JIT fast-TLB entry (virtual page tag, host-address addend and
/// permission/world/PMP/MMIO metadata).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FastTlbEntry {
    /// Guest virtual page number (`va >> 12`), `u64::MAX` when invalid.
    pub tag: u64,
    /// Host address addend: `host_addr = addend + va`.
    pub addend: u64,
    /// Permission/world/PMP/MMIO metadata validated at fill time.
    pub flags: u64,
    /// Guest physical page number backing this entry (diagnostics/tests).
    pub aux: u64,
}

impl FastTlbEntry {
    pub const fn invalid() -> Self {
        Self {
            tag: u64::MAX,
            addend: 0,
            flags: 0,
            aux: 0,
        }
    }
}

const _: () = assert!(std::mem::size_of::<FastTlbEntry>() == (1 << FAST_TLB_ENTRY_SHIFT));
