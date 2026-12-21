//! AArch64 JIT frontend (core integer subset).

mod emit;
mod frontend;
mod helpers;
mod state;
mod support;

pub use rhetsim_tcg::runtime::HelperContext;

pub use frontend::{helper_symbols, ArmFrontend, ArmJitEngine, ArmKey};
pub use state::{
    ArmHelperContext, ArmJitState, EXIT_BLOCK_END, EXIT_FAULT, EXIT_SVC, EXIT_UNDEFINED, EXIT_WFI,
};
