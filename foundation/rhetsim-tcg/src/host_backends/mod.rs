//! Cranelift host backends and native-backend selection.

pub mod aarch64;
pub mod x86_64;

use crate::host_backend::HelperSymbol;
use crate::ir::{CompiledBlock, TcgBlock};
use cranelift_codegen::ir::types::I64;
use cranelift_codegen::ir::{AbiParam, FuncRef, Function, Signature, Type};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module};
use std::collections::HashMap;

/// The host backend selected for this build's target architecture.
#[cfg(target_arch = "x86_64")]
pub type NativeHostBackend = x86_64::CraneliftJitBackend;
#[cfg(target_arch = "aarch64")]
pub type NativeHostBackend = aarch64::CraneliftJitBackend;

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("rhetsim-tcg host backends support x86_64 and aarch64 hosts");

/// Build the backend targeting the host ISA.
pub fn native_backend(symbols: &[HelperSymbol]) -> NativeHostBackend {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::CraneliftJitBackend::new(symbols)
    }
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::CraneliftJitBackend::new(symbols)
    }
}

struct HelperSpec {
    name: &'static str,
    params: Vec<Type>,
    returns: Vec<Type>,
    address: *const u8,
}

/// Shared Cranelift JIT implementation parameterized by target triple.
pub(crate) struct CraneliftBackend {
    module: JITModule,
    helpers: HashMap<&'static str, FuncId>,
    symbols: Vec<HelperSpec>,
    triple: &'static str,
    counter: u64,
    arch_name: &'static str,
}

fn build_module(triple: &str, symbols: &[HelperSpec]) -> JITModule {
    let mut flag_builder = settings::builder();
    // Blocks average ~5 instructions, so compile time dominates; the
    // optimizer costs far more than the generated code saves.
    flag_builder.set("opt_level", "none").unwrap();
    flag_builder.set("enable_verifier", "false").unwrap();
    flag_builder.set("unwind_info", "false").unwrap();
    flag_builder.set("enable_alias_analysis", "false").unwrap();
    flag_builder.set("is_pic", "false").unwrap();
    let isa_builder = cranelift_codegen::isa::lookup_by_name(triple)
        .unwrap_or_else(|error| panic!("host target ISA '{triple}' is unavailable: {error}"));
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .unwrap();

    let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
    for symbol in symbols {
        builder.symbol(symbol.name, symbol.address);
    }
    JITModule::new(builder)
}

fn declare_helpers(
    module: &mut JITModule,
    symbols: &[HelperSpec],
) -> HashMap<&'static str, FuncId> {
    let mut helpers = HashMap::new();
    for symbol in symbols {
        let mut signature = module.make_signature();
        for param in &symbol.params {
            signature.params.push(AbiParam::new(*param));
        }
        for result in &symbol.returns {
            signature.returns.push(AbiParam::new(*result));
        }
        let id = module
            .declare_function(symbol.name, Linkage::Import, &signature)
            .unwrap();
        helpers.insert(symbol.name, id);
    }
    helpers
}

impl CraneliftBackend {
    pub(crate) fn new(
        symbols: &[HelperSymbol],
        triple: &'static str,
        arch_name: &'static str,
    ) -> Self {
        let specs: Vec<HelperSpec> = symbols
            .iter()
            .map(|symbol| HelperSpec {
                name: symbol.name,
                params: symbol.params.to_vec(),
                returns: symbol.returns.to_vec(),
                address: symbol.address,
            })
            .collect();
        let mut module = build_module(triple, &specs);
        let helpers = declare_helpers(&mut module, &specs);
        Self {
            module,
            helpers,
            symbols: specs,
            triple,
            counter: 0,
            arch_name,
        }
    }

    pub(crate) fn arch_name(&self) -> &'static str {
        self.arch_name
    }

    pub(crate) fn call_conv(&self) -> CallConv {
        self.module.isa().default_call_conv()
    }

    pub(crate) fn target_config(&self) -> TargetFrontendConfig {
        self.module.target_config()
    }

    pub(crate) fn declare_helper(&mut self, function: &mut Function, name: &str) -> FuncRef {
        let id = *self
            .helpers
            .get(name)
            .unwrap_or_else(|| panic!("unknown TCG helper '{name}'"));
        self.module.declare_func_in_func(id, function)
    }

    /// Replace the finalized JIT module so previously compiled code memory
    /// can be reclaimed. All pointers previously returned by `compile` become
    /// stale and must not be executed after this call.
    pub(crate) fn reset(&mut self) {
        let mut module = build_module(self.triple, &self.symbols);
        let helpers = declare_helpers(&mut module, &self.symbols);
        let old = std::mem::replace(&mut self.module, module);
        // SAFETY: The engine clears all block and fast-TB caches before
        // calling `reset_module`; the old module's finalized code is no longer
        // referenced and `JITModule::free_memory` consumes the module.
        unsafe {
            old.free_memory();
        }
        self.helpers = helpers;
        self.counter = 0;
    }

    pub(crate) fn compile(&mut self, block: TcgBlock) -> Option<CompiledBlock> {
        self.counter += 1;
        let mut signature = Signature::new(self.call_conv());
        signature.params.push(AbiParam::new(I64));
        signature.params.push(AbiParam::new(I64));
        let name = format!("tb_{}", self.counter);
        let func_id = self
            .module
            .declare_function(&name, Linkage::Local, &signature)
            .ok()?;
        let mut context = Context::for_function(block.function);
        // Validate before codegen: malformed frontend IR must report a
        // translation failure and fall back to the interpreter rather than
        // panicking inside a later Cranelift pass.
        if context.verify(self.module.isa()).is_err() {
            return None;
        }
        self.module.define_function(func_id, &mut context).ok()?;
        self.module.finalize_definitions().ok()?;
        let code = self.module.get_finalized_function(func_id);
        Some(CompiledBlock {
            code,
            guest_pc: block.guest_pc,
            guest_end_pc: block.guest_end_pc,
            insn_count: block.insn_count,
        })
    }
}
