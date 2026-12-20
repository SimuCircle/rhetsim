//! Vector register-group layout helpers shared by the RVV semantics.

/// Size of a vector register group in registers, as an exact rational.
///
/// The vector ISA derives an operand's EMUL from its element width (EEW),
/// the configured SEW and LMUL: `EMUL = (EEW/SEW) * LMUL`. All widths and
/// LMULs are powers of two, so the fraction is exact. Fractional EMULs
/// occupy part of one register; Spike models them as `max(1, EMUL)` for
/// stepping and treats alignment as vacuous.
#[derive(Clone, Copy)]
pub(crate) struct Emul {
    pub(crate) num: u64,
    pub(crate) den: u64,
}

impl Emul {
    pub(crate) fn new(eew: u64, vsew: u64, lmul_num: u64, lmul_den: u64) -> Self {
        Self {
            num: eew * lmul_num,
            den: vsew * lmul_den,
        }
    }

    /// Register count used for group stepping and overlap intervals.
    pub(crate) fn regs(self) -> u64 {
        if self.num >= self.den {
            self.num / self.den
        } else {
            1
        }
    }

    /// RVV requires 1/8 <= EMUL <= 8.
    pub(crate) fn legal(self) -> bool {
        self.num * 8 >= self.den && self.num <= 8 * self.den
    }

    /// Group-base alignment: only integer EMULs constrain the register
    /// number; fractional groups may start at any register.
    pub(crate) fn aligned(self, base: u8) -> bool {
        self.num < self.den || u64::from(base) % (self.num / self.den) == 0
    }
}

/// Spike's `is_overlapped`: register-group intervals [start, start+size).
pub(crate) fn groups_overlap(a_start: u64, a_size: u64, b_start: u64, b_size: u64) -> bool {
    let a_size = a_size.max(1);
    let b_size = b_size.max(1);
    let a_end = a_start + a_size;
    let b_end = b_start + b_size;
    a_end.max(b_end) - a_start.min(b_start) < a_size + b_size
}

/// Alignment for a group of `regs` whole registers (whole-register moves).
pub(crate) fn reg_group_aligned(base: u8, regs: u64) -> bool {
    regs <= 1 || u64::from(base) % regs == 0
}

/// Spike's `is_overlapped_widen`, used when a narrow source is widened into
/// a destination group of twice the size.
pub(crate) fn groups_overlap_widen(a_start: u64, a_size: u64, b_start: u64, b_size: u64) -> bool {
    let a_size = a_size.max(1);
    let b_size = b_size.max(1);
    let a_end = a_start + a_size;
    let b_end = b_start + b_size;
    if a_start < b_start
        && groups_overlap(a_start, a_size, b_start, b_size)
        && !groups_overlap(a_start, a_size, b_start + b_size, b_size)
    {
        return false;
    }
    a_end.max(b_end) - a_start.min(b_start) < a_size + b_size
}
