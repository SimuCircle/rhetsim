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
