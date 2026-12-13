//! AArch64 CPU component
pub fn register() {}
pub mod cpu;
pub mod frontend;
pub mod mmu;

// The instruction decoder and the TCG frontend live in this component.
pub use frontend::decode;
