//! RISC-V CPU profiles.
//!
//! The registry lives in the dependency-free `rhetsim-cpu-profile` crate so the
//! manifest and device-tree layers can validate `cpu_type` values without
//! pulling in Cranelift. Re-exported here to keep the frontend path stable.

pub use rhetsim_cpu_profile::*;
