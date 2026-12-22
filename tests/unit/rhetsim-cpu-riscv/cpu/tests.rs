// Instruction encodings are written with explicit zero fields for clarity.
#![allow(clippy::identity_op)]
#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_cpu_riscv::csr;
use support::cpu::{cpu_with_ram, cpu_with_ram_type};

use rhetsim_cpu_riscv::cpu::*;
use rhetsim_cpu_riscv::fp_math;
use rhetsim_cpu_riscv::pmp;
use rhetsim_cpu_riscv::profile::RiscvCpuType;
use rhetsim_kit::backend::ExecutionBackend;
use rhetsim_kit::boot::MachineCoreControl;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::mem::MemAccessSize;
use std::sync::Arc;

mod helpers;
mod jit;
mod scalar;
mod system;
mod thead;
mod vector;
mod vector_fixed;
mod vector_fp;
mod vector_memory;
mod wrap;
