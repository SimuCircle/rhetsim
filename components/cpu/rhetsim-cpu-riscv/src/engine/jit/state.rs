//! JIT guest state layout, exit codes and translation-block keys.

pub(crate) const EXIT_ECALL: u64 = 1;
pub(crate) const EXIT_TRAP: u64 = 2;
pub(crate) const EXIT_BLOCK_END: u64 = 3;
pub(crate) const EXIT_CSR: u64 = 4;
pub(crate) const EXIT_MRET: u64 = 5;
pub(crate) const EXIT_SRET: u64 = 6;
pub(crate) const EXIT_WFI: u64 = 7;
pub(crate) const EXIT_SFENCE: u64 = 8;
pub(crate) const EXIT_AMO: u64 = 9;
pub(crate) const EXIT_FENCEI: u64 = 10;
pub(crate) const EXIT_EBREAK: u64 = 11;
pub(crate) const EXIT_FAULT: u64 = 12;
pub(crate) const EXIT_FENCE: u64 = 13;

pub use crate::isa::mmu::{
    FastTlbEntry, FAST_TLB_ENTRY_SHIFT, FAST_TLB_FLAG_PMP_PAGE, FAST_TLB_FLAG_READ,
    FAST_TLB_FLAG_WORLD_NORMAL, FAST_TLB_FLAG_WORLD_SECURE, FAST_TLB_FLAG_WRITE, FAST_TLB_MASK,
    FAST_TLB_SIZE,
};

pub(crate) const STATE_FREGS: i32 = 304;
pub(crate) const STATE_FCSR: i32 = 312;
pub(crate) const STATE_FP_DIRTY: i32 = 320;
pub(crate) const STATE_FS: i32 = 328;
pub(crate) const STATE_RESERVATION: i32 = 336;

#[repr(C)]
pub struct JitCpuState {
    pub regs: [u64; 32],
    pub pc: u64,
    pub exit_reason: u64,
    pub exit_pc: u64,
    pub _pad: u64,
    pub insn_count: u64,
    pub raw_insn: u64,
    /// Pointer to the CPU's 32 floating-point register bit patterns.
    ///
    /// Keeping the FP registers behind a pointer avoids copying 256 bytes on
    /// every translation-block entry; only `fcsr` and `fp_dirty` travel by
    /// value.
    pub fregs: *mut u64,
    /// `fcsr` (fflags | frm | fcsr) as read at block entry.
    pub fcsr: u64,
    /// Set by translated code when an FP instruction retires.
    pub fp_dirty: u64,
    /// `mstatus.FS` (`MSTATUS_FS_MASK`); FP instructions trap when zero.
    pub fs: u64,
    /// Nonzero when an LR reservation is active at block entry; the fast
    /// store path is disabled so the helper can invalidate the reservation.
    pub reservation_active: u64,
}

// The generated code accesses these fields at hard-coded offsets.
rhetsim_tcg::assert_state_offsets! {
    JitCpuState;
    pc => 256,
    exit_reason => 264,
    exit_pc => 272,
    insn_count => 288,
    raw_insn => 296,
    fregs => 304,
    fcsr => 312,
    fp_dirty => 320,
    fs => 328,
    reservation_active => 336,
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub struct TbKey {
    pc: u64,
    priv_mode: u8,
    satp: u64,
}

impl TbKey {
    /// Build a translation-block key for a guest PC and translation context.
    pub fn new(pc: u64, priv_mode: u8, satp: u64) -> Self {
        Self {
            pc,
            priv_mode,
            satp,
        }
    }

    pub(crate) fn pc(&self) -> u64 {
        self.pc
    }
}

/// Cheap hash for the direct-mapped cache: `pc` dominates, while privilege
/// and `satp` distinguish otherwise identical guest PCs.
pub(crate) fn tb_cache_index(key: &TbKey) -> usize {
    let mixed = key.pc.rotate_left(7).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ key.satp.rotate_left(23)
        ^ key.priv_mode as u64;
    (mixed >> 32) as usize
}
