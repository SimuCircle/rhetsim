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
    fn new(access: AccessType, va: u64) -> Self {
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
    let mode = (satp >> 60) & 0xF;
    if mode == 0 || priv_mode == 3 {
        return Ok(va);
    }

    let root_ppn = satp & 0x0FFF_FFFF_FFFF;
    let vpn = [(va >> 12) & 0x1FF, (va >> 21) & 0x1FF, (va >> 30) & 0x1FF];
    let page_offset = va & 0xFFF;

    let mut a = root_ppn * PAGESIZE;

    for level in (0..LEVELS).rev() {
        let pte_addr = a + vpn[level] * PTESIZE;
        let pte = phys_read_u64(pte_addr) & !pte_attr_mask;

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
                return Ok((ppn << 12) | page_offset);
            }

            let mut pa = page_offset;
            for (l, &vpn_l) in vpn.iter().enumerate() {
                let bits = if l < level {
                    vpn_l
                } else {
                    (ppn >> (l * 9)) & 0x1FF
                };
                pa |= bits << (12 + l * 9);
            }
            return Ok(pa);
        }

        // Non-leaf: descend
        let ppn = (pte >> 10) & 0x0FFF_FFFF_FFFF;
        a = ppn * PAGESIZE;
    }

    Err(PageFault::new(access, va))
}

fn check_perm(
    pte: u64,
    access: AccessType,
    priv_mode: u8,
    mstatus: u64,
    va: u64,
) -> Result<(), PageFault> {
    let u_bit = pte & PTE_U != 0;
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
            if pte & PTE_X == 0 {
                return Err(PageFault::new(access, va));
            }
            if priv_mode == 1 && u_bit {
                return Err(PageFault::new(access, va));
            }
        }
        AccessType::Load => {
            if pte & PTE_R == 0 && !(mxr && pte & PTE_X != 0) {
                return Err(PageFault::new(access, va));
            }
        }
        AccessType::Store => {
            if pte & PTE_W == 0 {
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
    valid: bool,
}

impl TlbEntry {
    const fn empty() -> Self {
        Self {
            va_page: 0,
            pa_page: 0,
            perm: 0,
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

    pub fn lookup(&self, va: u64, access: AccessType) -> Option<u64> {
        let va_page = va >> 12;
        let idx = (va_page as usize) & (TLB_SIZE - 1);
        let e = &self.entries[idx];
        if !e.valid || e.va_page != va_page {
            return None;
        }
        if e.perm & access_mask(access) == 0 {
            return None;
        }
        Some((e.pa_page << 12) | (va & 0xFFF))
    }

    pub fn fill(&mut self, va: u64, pa: u64, access: AccessType) {
        let va_page = va >> 12;
        let pa_page = pa >> 12;
        let idx = (va_page as usize) & (TLB_SIZE - 1);
        let mask = access_mask(access);
        let e = &mut self.entries[idx];
        if e.valid && e.va_page == va_page {
            e.perm |= mask;
        } else {
            *e = TlbEntry {
                va_page,
                pa_page,
                perm: mask,
                valid: true,
            };
        }
    }
}

fn access_mask(access: AccessType) -> u8 {
    match access {
        AccessType::Load => 1,
        AccessType::Store => 2,
        AccessType::Fetch => 4,
    }
}
