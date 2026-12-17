//! Concrete architecture boot adapters linked by the production composition
//! root. The CLI depends only on this façade, not on component crates.

pub use rhetsim_cpu_riscv::{csr, AtomicMonitor, RiscvCpu};
pub use rhetsim_intc_clint::Clint;
pub use rhetsim_intc_plic::Plic;
pub use rhetsim_misc_sifive_test::{ResetRequest, SiFiveTest};
