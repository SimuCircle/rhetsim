//! Physical Memory Protection (PMP) with the Smepmp security enhancements.
//!
//! PMP is checked on the physical address of every fetch, load and store.
//! Entries with `L=0` only apply to S/U-mode; locked entries (`L=1`) also
//! restrict M-mode. The Smepmp `mseccfg.MML`/`MMWP` bits switch M-mode to a
//! deny-by-default policy with the extended permission table from the
//! Smepmp specification.

use crate::csr::CsrFile;
use crate::mmu::AccessType;

/// PMP entry permission bits in a `pmpcfg` byte.
pub const PMP_R: u8 = 1 << 0;
/// Write permission.
pub const PMP_W: u8 = 1 << 1;
/// Execute permission.
pub const PMP_X: u8 = 1 << 2;
/// Address-matching mode field (R=0, W/O=0 on RV64): OFF/na4/NAPOT/TOR.
pub const PMP_A_MASK: u8 = 3 << 3;
/// Lock bit: the entry also applies to M-mode and resists writes.
pub const PMP_L: u8 = 1 << 7;

/// Number of implemented PMP entries (16, like the C908).
pub const NUM_ENTRIES: usize = 16;

/// `pmpaddr` holds address bits [55:2].
pub const PMPADDR_MASK: u64 = (1 << 54) - 1;

/// Smepmp `mseccfg` bits.
pub const MSECCFG_MML: u64 = 1 << 0;
pub const MSECCFG_MMWP: u64 = 1 << 1;
pub const MSECCFG_RLB: u64 = 1 << 2;

/// Address matching modes.
const A_OFF: u8 = 0;
const A_TOR: u8 = 1;
const A_NA4: u8 = 2;
const A_NAPOT: u8 = 3;

const PRV_M: u8 = 3;

/// Read one PMP configuration byte out of the packed `pmpcfg` registers.
pub fn cfg_byte(pmpcfg: &[u64; 2], index: usize) -> u8 {
    ((pmpcfg[index / 8] >> ((index % 8) * 8)) & 0xFF) as u8
}

fn set_cfg_byte(pmpcfg: &mut [u64; 2], index: usize, value: u8) {
    let shift = (index % 8) * 8;
    let mask = 0xFFu64 << shift;
    pmpcfg[index / 8] = (pmpcfg[index / 8] & !mask) | ((value as u64) << shift);
}

fn a_field(cfg: u8) -> u8 {
    (cfg & PMP_A_MASK) >> 3
}

/// Convert L/R/W/X permission bits into the Smepmp truth-table operation
/// number ({L, R, W, X} as a 4-bit value).
fn smepmp_operation(cfg: u8) -> u8 {
    ((cfg & PMP_L) >> 4) | ((cfg & PMP_R) << 2) | (cfg & PMP_W) | ((cfg & PMP_X) >> 2)
}

/// Whether `value` is rejected as a pmpcfg write while MML=1 and RLB=0.
/// Adding executable M-mode-only or locked Shared-Region rules is forbidden.
fn invalid_smepmp_cfg(mml: bool, rlb: bool, value: u8) -> bool {
    mml && !rlb && matches!(smepmp_operation(value), 9 | 10 | 11 | 13)
}

/// True when writes to this PMP entry are ignored.
pub fn entry_locked(mseccfg: u64, pmpcfg: &[u64; 2], index: usize) -> bool {
    if mseccfg & MSECCFG_RLB != 0 {
        return false;
    }
    cfg_byte(pmpcfg, index) & PMP_L != 0
}

/// Write one PMP configuration byte, honouring the Smepmp locking rules.
///
/// Returns true when the stored value changed (the caller must then flush
/// translation caches).
pub fn write_cfg(mseccfg: u64, pmpcfg: &mut [u64; 2], index: usize, value: u8) -> bool {
    let mml = mseccfg & MSECCFG_MML != 0;
    let rlb = mseccfg & MSECCFG_RLB != 0;

    if !rlb {
        if entry_locked(mseccfg, pmpcfg, index) {
            return false;
        }
        if invalid_smepmp_cfg(mml, rlb, value) {
            return false;
        }
    }
    if cfg_byte(pmpcfg, index) == value {
        return false;
    }
    // Without MML the R=0, W=1 encoding is reserved and ignored.
    if !mml && value & PMP_W != 0 && value & PMP_R == 0 {
        return false;
    }
    set_cfg_byte(pmpcfg, index, value);
    true
}

/// Write one `pmpaddr` register, honouring the locking rules.
///
/// Returns true when the stored value changed.
pub fn write_addr(
    mseccfg: u64,
    pmpcfg: &[u64; 2],
    pmpaddr: &mut [u64; 16],
    index: usize,
    value: u64,
) -> bool {
    // A locked next entry in TOR mode also protects this address register.
    if index + 1 < NUM_ENTRIES {
        let next = cfg_byte(pmpcfg, index + 1);
        if a_field(next) == A_TOR && next & PMP_L != 0 && mseccfg & MSECCFG_RLB == 0 {
            return false;
        }
    }
    if entry_locked(mseccfg, pmpcfg, index) {
        return false;
    }
    let value = value & PMPADDR_MASK;
    if pmpaddr[index] == value {
        return false;
    }
    pmpaddr[index] = value;
    true
}

/// Write `mseccfg`, applying the Smepmp sticky-bit and RLB rules.
///
/// Returns true when a policy bit changed (translation caches must be
/// flushed).
pub fn write_mseccfg(mseccfg: &mut u64, cfg: &[u64; 2], value: u64) -> bool {
    let old = *mseccfg;
    let mut value = value;

    // RLB cannot be enabled once any entry is locked.
    if old & MSECCFG_RLB == 0 && (0..NUM_ENTRIES).any(|i| entry_locked(old, cfg, i)) {
        value &= !MSECCFG_RLB;
    }
    // MML and MMWP are sticky: once enabled they cannot be cleared.
    let sticky = old & (MSECCFG_MML | MSECCFG_MMWP);
    *mseccfg = (value & (MSECCFG_MML | MSECCFG_MMWP | MSECCFG_RLB)) | sticky;
    *mseccfg != old
}

fn pmp_access_bit(access: AccessType) -> u8 {
    match access {
        AccessType::Fetch => PMP_X,
        AccessType::Load => PMP_R,
        AccessType::Store => PMP_W,
    }
}

/// Decode the address range of entry `index`; `None` for disabled entries.
fn entry_range(cfg: u8, addr: u64, prev_addr: u64) -> Option<(u64, u64)> {
    match a_field(cfg) {
        A_OFF => None,
        A_TOR => {
            let start = prev_addr << 2;
            let end_exclusive = addr << 2;
            if end_exclusive <= start {
                None
            } else {
                Some((start, end_exclusive - 1))
            }
        }
        A_NA4 => {
            let start = addr << 2;
            Some((start, start + 3))
        }
        A_NAPOT => {
            let a = (addr << 2) | 0x3;
            Some((a & (a + 1), a | (a + 1)))
        }
        _ => None,
    }
}

/// Permission mask granted by a matching entry.
fn entry_perms(cfg: u8, mode: u8, mml: bool) -> u8 {
    let rwx = PMP_R | PMP_W | PMP_X;
    if !mml {
        let mut allowed = rwx;
        if mode != PRV_M || cfg & PMP_L != 0 {
            allowed &= cfg;
        }
        return allowed;
    }

    // Smepmp extended truth table, keyed by the 4-bit operation
    // {L, R, W, X}.
    let op = smepmp_operation(cfg);
    if mode == PRV_M {
        match op {
            2 | 3 | 14 => PMP_R | PMP_W,
            9 | 10 => PMP_X,
            11 | 13 => PMP_R | PMP_X,
            12 | 15 => PMP_R,
            _ => 0,
        }
    } else {
        match op {
            1 | 10 | 11 => PMP_X,
            2 | 4 | 15 => PMP_R,
            3 | 6 => PMP_R | PMP_W,
            5 => PMP_R | PMP_X,
            7 => PMP_R | PMP_W | PMP_X,
            _ => 0,
        }
    }
}

/// Privileges allowed when no PMP entry matches.
fn default_perms(mode: u8, access: AccessType, mseccfg: u64) -> u8 {
    if mseccfg & MSECCFG_MMWP != 0 {
        return 0;
    }
    if mseccfg & MSECCFG_MML != 0 {
        // MML: M-mode keeps read/write access but needs an explicit rule
        // to execute; every other mode is denied.
        if mode == PRV_M && !matches!(access, AccessType::Fetch) {
            return PMP_R | PMP_W;
        }
        return 0;
    }
    if mode == PRV_M {
        PMP_R | PMP_W | PMP_X
    } else {
        0
    }
}

/// Check whether `mode` may perform `access` to physical range
/// `[addr, addr + size)`.
pub fn check(csr: &CsrFile, mode: u8, addr: u64, size: u64, access: AccessType) -> bool {
    let mseccfg = csr.mseccfg;
    let mml = mseccfg & MSECCFG_MML != 0;
    let need = pmp_access_bit(access);
    let Some(end) = addr.checked_add(size.max(1) - 1) else {
        return false;
    };

    let mut num_rules = 0usize;
    for i in 0..NUM_ENTRIES {
        if a_field(cfg_byte(&csr.pmpcfg, i)) != A_OFF {
            num_rules += 1;
        }
    }
    if num_rules == 0 {
        return default_perms(mode, access, mseccfg) & need == need;
    }

    for i in 0..NUM_ENTRIES {
        let cfg = cfg_byte(&csr.pmpcfg, i);
        let prev = if i == 0 { 0 } else { csr.pmpaddr[i - 1] };
        let Some((start, range_end)) = entry_range(cfg, csr.pmpaddr[i], prev) else {
            continue;
        };
        // The lowest-numbered entry overlapping any byte of the access
        // decides it. That entry must contain the whole access; a partial
        // overlap (including an access interval that encloses a small rule
        // with both endpoints outside it) is denied per the PMP spec.
        if addr > range_end || end < start {
            continue;
        }
        if addr >= start && end <= range_end {
            return entry_perms(cfg, mode, mml) & need == need;
        }
        return false;
    }

    default_perms(mode, access, mseccfg) & need == need
}
