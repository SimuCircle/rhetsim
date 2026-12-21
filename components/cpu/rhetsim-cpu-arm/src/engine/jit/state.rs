//! Shared JIT guest state layout and exit codes.

use rhetsim_tcg::runtime::HelperContext;

pub const EXIT_BLOCK_END: u64 = 1;
pub const EXIT_SVC: u64 = 2;
pub const EXIT_FAULT: u64 = 3;
pub const EXIT_WFI: u64 = 4;
pub const EXIT_UNDEFINED: u64 = 5;

/// Compatibility alias for the shared helper context.
pub type ArmHelperContext = HelperContext;

#[repr(C)]
pub struct ArmJitState {
    pub regs: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    /// NZCV in bits [31:28], matching the interpreter's `nzcv` field.
    pub nzcv: u64,
    pub daif: u64,
    pub vbar_el1: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
    pub eret_applied: u64,
    pub exit_reason: u64,
    pub exit_pc: u64,
    pub insn_count: u64,
}

pub(super) const STATE_SP: i32 = 31 * 8;
pub(super) const STATE_PC: i32 = STATE_SP + 8;
pub(super) const STATE_NZCV: i32 = STATE_PC + 8;
pub(super) const STATE_DAIF: i32 = STATE_NZCV + 8;
pub(super) const STATE_VBAR: i32 = STATE_DAIF + 8;
pub(super) const STATE_ELR: i32 = STATE_VBAR + 8;
pub(super) const STATE_SPSR: i32 = STATE_ELR + 8;
pub(super) const STATE_ERET_FLAG: i32 = STATE_SPSR + 8;
pub(super) const STATE_EXIT_REASON: i32 = STATE_ERET_FLAG + 8;
pub(super) const STATE_EXIT_PC: i32 = STATE_EXIT_REASON + 8;
pub(super) const STATE_INSNS: i32 = STATE_EXIT_PC + 8;

rhetsim_tcg::assert_state_offsets! {
    ArmJitState;
    sp => STATE_SP as usize,
    pc => STATE_PC as usize,
    nzcv => STATE_NZCV as usize,
    daif => STATE_DAIF as usize,
    vbar_el1 => STATE_VBAR as usize,
    elr_el1 => STATE_ELR as usize,
    spsr_el1 => STATE_SPSR as usize,
    eret_applied => STATE_ERET_FLAG as usize,
    exit_reason => STATE_EXIT_REASON as usize,
    exit_pc => STATE_EXIT_PC as usize,
    insn_count => STATE_INSNS as usize,
}
