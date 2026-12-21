//! AArch64 Stage-1 EL1/E0 4 KiB-granule MMU.
//!
//! Implements page-table walks with permission, access-flag and execute-never
//! checking, a small TLB with ASID/global handling, and a fault encoding that
//! maps directly to ESR_EL1 ISS DFSC/IFSC values.

use crate::isa::arch::ExceptionLevel;
use crate::isa::sysreg::SysRegFile;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{AddressTranslator, MemAccessKind, MemAccessSize};
use rhetsim_kit::security::SecurityWorld;
use std::sync::{Arc, Mutex};

/// Data/instruction access kind used for translation and permission checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessType {
    Fetch,
    Load,
    Store,
}

/// Fault raised by translation or a physical memory access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessFault {
    pub access: AccessType,
    pub va: u64,
    /// ESR_EL1 ISS DFSC/IFSC fault status code.
    pub fsc: u8,
    /// Translation level (0..=3) for translation/permission/AF faults.
    pub level: u8,
}

impl AccessFault {
    pub fn new(access: AccessType, va: u64, fsc: u8, level: u8) -> Self {
        Self {
            access,
            va,
            fsc,
            level,
        }
    }

    pub fn translation(access: AccessType, va: u64, level: u8) -> Self {
        Self::new(access, va, 0x04 + level, level)
    }

    pub fn access_flag(access: AccessType, va: u64, level: u8) -> Self {
        Self::new(access, va, 0x08 + level, level)
    }

    pub fn permission(access: AccessType, va: u64, level: u8) -> Self {
        Self::new(access, va, 0x0C + level, level)
    }

    pub fn address_size(access: AccessType, va: u64) -> Self {
        Self::new(access, va, 0x00, 0)
    }

    pub fn alignment(access: AccessType, va: u64) -> Self {
        Self::new(access, va, 0x21, 0)
    }

    /// External abort raised by the memory bus.
    pub fn external(access: AccessType, va: u64) -> Self {
        Self::new(access, va, 0x10, 0)
    }
}

/// Page-table walk configuration snapshot from EL1 system registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MmuConfig {
    pub sctlr: u64,
    pub tcr: u64,
    pub ttbr0: u64,
    pub ttbr1: u64,
    pub mair: u64,
}

impl MmuConfig {
    pub fn from_sysregs(regs: &SysRegFile) -> Self {
        Self {
            sctlr: regs.sctlr_el1,
            tcr: regs.tcr_el1,
            ttbr0: regs.ttbr0_el1,
            ttbr1: regs.ttbr1_el1,
            mair: regs.mair_el1,
        }
    }

    pub fn enabled(&self) -> bool {
        self.sctlr & 1 != 0
    }
}

const DESC_VALID: u64 = 1 << 0;
const DESC_TABLE_OR_PAGE: u64 = 1 << 1;
const DESC_AF: u64 = 1 << 10;
const DESC_NG: u64 = 1 << 11;
const DESC_UXN: u64 = 1 << 54;
const DESC_PXN: u64 = 1 << 53;
const ADDR_MASK_4K: u64 = 0x0000_FFFF_FFFF_F000;
const ADDR_MASK_2M: u64 = 0x0000_FFFF_FFE0_0000;
const ADDR_MASK_1G: u64 = 0x0000_FFFF_C000_0000;
const TCR_HA: u64 = 1 << 39;
const TCR_TG0_SHIFT: u32 = 14;
const TCR_TG1_SHIFT: u32 = 30;
const TCR_EPD0: u64 = 1 << 7;
const TCR_EPD1: u64 = 1 << 23;

const TLB_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, Default)]
struct TlbEntry {
    valid: bool,
    va_page: u64,
    asid: u16,
    global: bool,
    pa_base: u64,
    offset_mask: u64,
    level: u8,
    ap: u8,
    uxn: bool,
    pxn: bool,
}

impl TlbEntry {
    fn matches(&self, va_page: u64, asid: u16) -> bool {
        self.valid && self.va_page == va_page && (self.global || self.asid == asid)
    }
}

#[derive(Default)]
struct Tlb {
    entries: Vec<TlbEntry>,
    next: usize,
}

impl Tlb {
    fn lookup(&self, va_page: u64, asid: u16) -> Option<TlbEntry> {
        self.entries
            .iter()
            .copied()
            .find(|entry| entry.matches(va_page, asid))
    }

    fn insert(&mut self, entry: TlbEntry) {
        if let Some(slot) = self.entries.iter_mut().find(|e| !e.valid) {
            *slot = entry;
            return;
        }
        if self.entries.len() < TLB_CAPACITY {
            self.entries.push(entry);
            return;
        }
        let index = self.next % TLB_CAPACITY;
        self.entries[index] = entry;
        self.next = (index + 1) % TLB_CAPACITY;
    }

    fn flush_all(&mut self) {
        self.entries.clear();
        self.next = 0;
    }

    fn flush_asid(&mut self, asid: u16) {
        self.entries
            .retain(|entry| !entry.valid || entry.global || entry.asid != asid);
    }

    fn flush_va(&mut self, va_page: u64, asid: u16, all_asids: bool) {
        self.entries.retain(|entry| {
            if !entry.valid || entry.va_page != va_page {
                return true;
            }
            !(all_asids || entry.global || entry.asid == asid)
        });
    }
}

struct MmuInner {
    config: MmuConfig,
    tlb: Tlb,
}

/// Stage-1 AArch64 MMU with its TLB.
pub struct ArmMmu {
    bus: Arc<MemBus>,
    inner: Mutex<MmuInner>,
}

/// TLBI operation decoded from the system instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlbInvalidation {
    All,
    AllAsid,
    Asid(u16),
    Va {
        va: u64,
        asid: u16,
        all_asids: bool,
        last_level: bool,
    },
}

impl ArmMmu {
    pub fn new(bus: Arc<MemBus>) -> Self {
        Self {
            bus,
            inner: Mutex::new(MmuInner {
                config: MmuConfig::default(),
                tlb: Tlb::default(),
            }),
        }
    }

    pub fn flush_all(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tlb
            .flush_all();
    }

    /// Synchronize the translation configuration snapshot from system
    /// registers (used by callers of the `AddressTranslator` trait).
    pub fn sync_from(&self, regs: &SysRegFile) {
        let config = MmuConfig::from_sysregs(regs);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::sync_config(&mut inner, config);
    }

    fn sync_config(inner: &mut MmuInner, config: MmuConfig) {
        let old = inner.config;
        let ttbr_mask = 0x0000_FFFF_FFFF_FFFE;
        let flush = old.sctlr != config.sctlr
            || old.tcr != config.tcr
            || old.mair != config.mair
            || (old.ttbr0 & ttbr_mask) != (config.ttbr0 & ttbr_mask)
            || (old.ttbr1 & ttbr_mask) != (config.ttbr1 & ttbr_mask);
        inner.config = config;
        if flush {
            inner.tlb.flush_all();
        }
    }

    /// Translate `va` with MMU configuration taken from `regs`.
    pub fn translate_state(
        &self,
        regs: &SysRegFile,
        el: ExceptionLevel,
        va: u64,
        access: AccessType,
    ) -> Result<u64, AccessFault> {
        let config = MmuConfig::from_sysregs(regs);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::sync_config(&mut inner, config);
        if !config.enabled() {
            return Ok(va);
        }
        self.translate_locked(&mut inner, config, el, va, access, None)
    }

    pub fn invalidate(&self, regs: &SysRegFile, op: TlbInvalidation) {
        let config = MmuConfig::from_sysregs(regs);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::sync_config(&mut inner, config);
        match op {
            TlbInvalidation::All | TlbInvalidation::AllAsid => inner.tlb.flush_all(),
            TlbInvalidation::Asid(asid) => inner.tlb.flush_asid(asid),
            TlbInvalidation::Va {
                va,
                asid,
                all_asids,
                ..
            } => inner.tlb.flush_va(va & !0xFFF, asid, all_asids),
        }
    }

    fn translate_locked(
        &self,
        inner: &mut MmuInner,
        config: MmuConfig,
        el: ExceptionLevel,
        va: u64,
        access: AccessType,
        asid_override: Option<u16>,
    ) -> Result<u64, AccessFault> {
        let tcr = config.tcr;
        let t0sz = (tcr & 0x3F) as u32;
        let t1sz = ((tcr >> 16) & 0x3F) as u32;
        let t1_selected = is_ttbr1_address(va, t1sz);
        let (selected_ttbr, tsz, tg_shift, epd) = if t1_selected {
            (
                config.ttbr1,
                t1sz,
                TCR_TG1_SHIFT,
                config.tcr & TCR_EPD1 != 0,
            )
        } else {
            (
                config.ttbr0,
                t0sz,
                TCR_TG0_SHIFT,
                config.tcr & TCR_EPD0 != 0,
            )
        };

        if epd {
            return Err(AccessFault::translation(access, va, 0));
        }
        let tg = (tcr >> tg_shift) & 0x3;
        let tg_is_4k = if t1_selected { tg == 0b10 } else { tg == 0b00 };
        if !tg_is_4k {
            // Only the 4 KiB granule is implemented in this milestone.
            return Err(AccessFault::translation(access, va, 0));
        }
        if tsz >= 64 {
            return Err(AccessFault::address_size(access, va));
        }
        let va_bits = 64 - tsz;
        if !(12..=48).contains(&va_bits) {
            return Err(AccessFault::address_size(access, va));
        }
        if !t1_selected && !is_ttbr0_address(va, t0sz) {
            return Err(AccessFault::address_size(access, va));
        }

        let asid = asid_override.unwrap_or((selected_ttbr >> 48) as u16);
        let va_page = va & !0xFFF;
        if let Some(entry) = inner.tlb.lookup(va_page, asid) {
            check_tlb_permissions(&entry, el, access, va)?;
            return Ok(entry.pa_base | (va & entry.offset_mask));
        }

        let levels = (va_bits - 12).div_ceil(9);
        if levels == 0 || levels > 4 {
            return Err(AccessFault::address_size(access, va));
        }
        let start_level = (4 - levels) as u8;
        let mut table = selected_ttbr & ADDR_MASK_4K;
        let mut level = start_level;

        let leaf = loop {
            let shift: u32 = 12 + 9 * u32::from(3 - level);
            let width = if level == start_level {
                va_bits - shift
            } else {
                9
            };
            let mask = if width >= 64 {
                u64::MAX
            } else {
                (1u64 << width) - 1
            };
            let index = (va >> shift) & mask;
            let desc_addr = table + index * 8;
            let desc = self
                .bus
                .read(desc_addr, MemAccessSize::U64, 0, SecurityWorld::Normal)
                .map_err(|_| AccessFault::new(access, va, 0x14 + level, level))?;

            if desc & DESC_VALID == 0 {
                return Err(AccessFault::translation(access, va, level));
            }
            let table_or_page = desc & DESC_TABLE_OR_PAGE != 0;

            if level == 3 {
                if !table_or_page {
                    return Err(AccessFault::translation(access, va, 3));
                }
                break Leaf {
                    desc,
                    desc_addr,
                    level,
                    pa_base: desc & ADDR_MASK_4K,
                    offset_mask: 0xFFF,
                };
            }

            if table_or_page {
                table = desc & ADDR_MASK_4K;
                level += 1;
                continue;
            }

            if level == 0 {
                return Err(AccessFault::translation(access, va, 0));
            }
            let (pa_base, offset_mask) = if level == 1 {
                (desc & ADDR_MASK_1G, 0x3FFF_FFFF)
            } else {
                (desc & ADDR_MASK_2M, 0x1F_FFFF)
            };
            break Leaf {
                desc,
                desc_addr,
                level,
                pa_base,
                offset_mask,
            };
        };

        let mut desc = leaf.desc;
        if desc & DESC_AF == 0 {
            if tcr & TCR_HA != 0 {
                desc |= DESC_AF;
                let _ = self.bus.write(
                    leaf.desc_addr,
                    MemAccessSize::U64,
                    desc,
                    0,
                    SecurityWorld::Normal,
                );
            } else {
                return Err(AccessFault::access_flag(access, va, leaf.level));
            }
        }

        let entry = make_tlb_entry(
            va_page,
            asid,
            desc,
            leaf.level,
            leaf.pa_base,
            leaf.offset_mask,
        );
        check_tlb_permissions(&entry, el, access, va)?;
        inner.tlb.insert(entry);
        Ok(entry.pa_base | (va & entry.offset_mask))
    }
}

struct Leaf {
    desc: u64,
    desc_addr: u64,
    level: u8,
    pa_base: u64,
    offset_mask: u64,
}

fn make_tlb_entry(
    va_page: u64,
    asid: u16,
    desc: u64,
    level: u8,
    pa_base: u64,
    offset_mask: u64,
) -> TlbEntry {
    TlbEntry {
        valid: true,
        va_page,
        asid,
        global: desc & DESC_NG == 0,
        pa_base,
        offset_mask,
        level,
        ap: ((desc >> 6) & 0x3) as u8,
        uxn: desc & DESC_UXN != 0,
        pxn: desc & DESC_PXN != 0,
    }
}

fn check_tlb_permissions(
    entry: &TlbEntry,
    el: ExceptionLevel,
    access: AccessType,
    va: u64,
) -> Result<(), AccessFault> {
    let el0 = el == ExceptionLevel::El0;
    match access {
        AccessType::Fetch => {
            if (el0 && entry.uxn) || (!el0 && entry.pxn) {
                return Err(AccessFault::permission(access, va, entry.level));
            }
        }
        AccessType::Load => {
            if el0 && entry.ap & 0x1 == 0 {
                return Err(AccessFault::permission(access, va, entry.level));
            }
        }
        AccessType::Store => {
            if el0 && entry.ap & 0x1 == 0 {
                return Err(AccessFault::permission(access, va, entry.level));
            }
            if entry.ap & 0x2 != 0 {
                return Err(AccessFault::permission(access, va, entry.level));
            }
        }
    }
    Ok(())
}

fn region_bits(va: u64, tsz: u32) -> u64 {
    if tsz == 0 || tsz >= 64 {
        return 0;
    }
    va >> (64 - tsz)
}

fn is_ttbr0_address(va: u64, t0sz: u32) -> bool {
    if t0sz == 0 || t0sz >= 64 {
        return true;
    }
    region_bits(va, t0sz) == 0
}

fn is_ttbr1_address(va: u64, t1sz: u32) -> bool {
    if t1sz == 0 || t1sz >= 64 {
        return false;
    }
    region_bits(va, t1sz) == ((1u64 << t1sz) - 1)
}

fn access_from_kind(kind: MemAccessKind) -> AccessType {
    match kind {
        MemAccessKind::Read => AccessType::Load,
        MemAccessKind::Write => AccessType::Store,
        MemAccessKind::Execute => AccessType::Fetch,
    }
}

impl AddressTranslator for ArmMmu {
    fn translate_s1(&self, va: u64, asid: u16, access: MemAccessKind) -> RhetResult<u64> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let config = inner.config;
        if !config.enabled() {
            return Ok(va);
        }
        self.translate_locked(
            &mut inner,
            config,
            ExceptionLevel::El1,
            va,
            access_from_kind(access),
            Some(asid),
        )
        .map_err(|fault| {
            RhetError::PermissionDenied(format!(
                "AArch64 stage-1 fault at VA 0x{:x}: fsc=0x{:x} level={}",
                fault.va, fault.fsc, fault.level
            ))
        })
    }

    fn translate_s2(&self, ipa: u64, _vmid: u16, _access: MemAccessKind) -> RhetResult<u64> {
        Ok(ipa)
    }

    fn flush_tlb_vmid(&self, _vmid: u16) {}

    fn flush_tlb_asid(&self, asid: u16) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tlb
            .flush_asid(asid);
    }
}
