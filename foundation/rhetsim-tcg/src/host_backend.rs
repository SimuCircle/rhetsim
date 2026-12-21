//! TcgHostBackend — host code-generation backend.

use crate::ir::{CompiledBlock, TcgBlock};
use cranelift_codegen::ir::{FuncRef, Function, Type};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};

/// A helper symbol the frontend may call from generated code.
pub struct HelperSymbol {
    pub name: &'static str,
    pub params: &'static [Type],
    pub returns: &'static [Type],
    pub address: *const u8,
}

pub trait TcgHostBackend {
    fn arch_name(&self) -> &'static str;

    /// Calling convention used by translated block and helper signatures.
    fn call_conv(&self) -> CallConv;

    /// Target configuration used while finalizing a translated function.
    fn target_config(&self) -> TargetFrontendConfig;

    /// Declare `name` in `function` and return its callable reference.
    fn declare_helper(&mut self, function: &mut Function, name: &str) -> FuncRef;

    /// Compile a translated block to native code.
    fn compile(&mut self, block: TcgBlock) -> Option<CompiledBlock>;

    /// Discard the current JIT module and all finalized code, rebuilding an
    /// empty module for future compilations.
    ///
    /// The caller must drop every [`CompiledBlock`] obtained from this
    /// backend before calling this method; the engine clears its block and
    /// fast caches around the call.
    fn reset_module(&mut self) {}
}
