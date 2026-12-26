//! RISC-V JIT frontend (integer, FP, bitmanip and compressed subsets).

mod emit;
mod frontend;
mod helpers;
mod state;

pub use rhetsim_tcg::runtime::HelperContext;

pub(crate) use frontend::MAX_TB_INSNS;
pub use frontend::{JitEngine, RiscvFrontend};
pub use helpers::helper_symbols;
pub(crate) use state::EXIT_BLOCK_END;
pub use state::{
    FastTlbEntry, JitCpuState, TbKey, FAST_TLB_ENTRY_SHIFT, FAST_TLB_MASK, FAST_TLB_SIZE,
};
pub(crate) use state::{
    FAST_TLB_FLAG_PMP_PAGE, FAST_TLB_FLAG_READ, FAST_TLB_FLAG_WORLD_NORMAL,
    FAST_TLB_FLAG_WORLD_SECURE, FAST_TLB_FLAG_WRITE,
};
