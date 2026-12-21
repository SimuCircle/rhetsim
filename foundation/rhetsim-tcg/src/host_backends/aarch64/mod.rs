//! Cranelift aarch64 host backend.
//!
//! Correctness-first backend for aarch64 hosts; performance tuning is out of
//! scope for the CPU-MOD host-backend seam.

use super::CraneliftBackend;
use crate::host_backend::{HelperSymbol, TcgHostBackend};
use crate::ir::{CompiledBlock, TcgBlock};
use cranelift_codegen::ir::{FuncRef, Function};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};

const TARGET_TRIPLE: &str = "aarch64-unknown-linux-gnu";
const ARCH_NAME: &str = "cranelift-aarch64";

pub struct CraneliftJitBackend {
    inner: CraneliftBackend,
}

impl CraneliftJitBackend {
    pub fn new(symbols: &[HelperSymbol]) -> Self {
        Self {
            inner: CraneliftBackend::new(symbols, TARGET_TRIPLE, ARCH_NAME),
        }
    }
}

impl TcgHostBackend for CraneliftJitBackend {
    fn arch_name(&self) -> &'static str {
        self.inner.arch_name()
    }

    fn call_conv(&self) -> CallConv {
        self.inner.call_conv()
    }

    fn target_config(&self) -> TargetFrontendConfig {
        self.inner.target_config()
    }

    fn declare_helper(&mut self, function: &mut Function, name: &str) -> FuncRef {
        self.inner.declare_helper(function, name)
    }

    fn compile(&mut self, block: TcgBlock) -> Option<CompiledBlock> {
        self.inner.compile(block)
    }

    fn reset_module(&mut self) {
        self.inner.reset();
    }
}

// The JIT module is only used behind the CPU's single-threaded execution
// pointer; the component marks the containing engine Send/Sync explicitly.
// SAFETY: all mutable compilation state is accessed through the owning
// engine under its synchronization; moving the handle between threads or
// sharing it follows the engine's Send/Sync contract.
unsafe impl Send for CraneliftJitBackend {}
// SAFETY: see the Send impl above; compilation calls are serialized by the
// owning engine.
unsafe impl Sync for CraneliftJitBackend {}
