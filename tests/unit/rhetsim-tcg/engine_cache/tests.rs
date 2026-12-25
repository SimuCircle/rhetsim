//! TcgEngine cache-bound and JIT-module rebuild tests.

use cranelift_codegen::ir::{Function, Signature, UserFuncName};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};
use rhetsim_tcg::engine::{TcgEngine, MAX_JIT_FUNCTIONS, MAX_TB_ENTRIES};
use rhetsim_tcg::frontend::TcgFrontend;
use rhetsim_tcg::host_backend::TcgHostBackend;
use rhetsim_tcg::ir::{CompiledBlock, TcgBlock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct FakeKey(u64);

struct FakeState {
    executed: Vec<usize>,
}

struct FakeContext;

struct FakeFrontend;

impl TcgFrontend for FakeFrontend {
    type State = FakeState;
    type Context = FakeContext;
    type Key = FakeKey;

    fn arch_name(&self) -> &'static str {
        "fake"
    }

    fn cache_index(key: &Self::Key) -> usize {
        key.0 as usize
    }

    fn translate<B: TcgHostBackend>(
        &mut self,
        _backend: &mut B,
        key: Self::Key,
        _fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Option<TcgBlock> {
        let function = Function::with_name_signature(
            UserFuncName::testcase("fake_block"),
            Signature::new(CallConv::SystemV),
        );
        Some(TcgBlock {
            function,
            guest_pc: key.0,
            guest_end_pc: key.0 + 4,
            insn_count: 1,
        })
    }

    fn execute(
        &self,
        block: &CompiledBlock,
        state: &mut Self::State,
        _context: &mut Self::Context,
    ) {
        state.executed.push(block.code as usize);
    }
}

#[derive(Default)]
struct BackendShared {
    resets: AtomicU64,
    generation: AtomicU64,
    fail_compile: std::sync::atomic::AtomicBool,
}

struct FakeBackend {
    shared: Arc<BackendShared>,
}

impl TcgHostBackend for FakeBackend {
    fn arch_name(&self) -> &'static str {
        "fake"
    }

    fn call_conv(&self) -> CallConv {
        CallConv::SystemV
    }

    fn target_config(&self) -> TargetFrontendConfig {
        unimplemented!("fake backend never builds Cranelift IR")
    }

    fn declare_helper(
        &mut self,
        _function: &mut Function,
        _name: &str,
    ) -> cranelift_codegen::ir::FuncRef {
        unimplemented!("fake backend has no helpers")
    }

    fn compile(&mut self, block: TcgBlock) -> Option<CompiledBlock> {
        if self.shared.fail_compile.load(Ordering::Acquire) {
            return None;
        }
        let generation = self.shared.generation.load(Ordering::Acquire);
        let code = ((generation << 32) | (block.guest_pc & 0xFFFF_FFFF)) as usize;
        Some(CompiledBlock {
            code: code as *const u8,
            guest_pc: block.guest_pc,
            guest_end_pc: block.guest_end_pc,
            insn_count: block.insn_count,
        })
    }

    fn reset_module(&mut self) {
        self.shared.resets.fetch_add(1, Ordering::AcqRel);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
    }
}

fn new_engine(shared: &Arc<BackendShared>) -> TcgEngine<FakeFrontend, FakeBackend> {
    TcgEngine::new(
        FakeFrontend,
        FakeBackend {
            shared: Arc::clone(shared),
        },
    )
}

fn dispatch(
    engine: &mut TcgEngine<FakeFrontend, FakeBackend>,
    state: &mut FakeState,
    key: u64,
) -> bool {
    engine.execute(state, &mut FakeContext, FakeKey(key), &|_| Err((1, 0)))
}

#[test]
fn default_cache_limits_are_documented_constants() {
    assert_eq!(MAX_TB_ENTRIES, 32768);
    assert_eq!(MAX_JIT_FUNCTIONS, 32768);
}

#[test]
fn tb_entry_limit_rebuilds_module_and_falls_back_once() {
    let shared = Arc::new(BackendShared::default());
    let mut engine = new_engine(&shared);
    let mut state = FakeState {
        executed: Vec::new(),
    };
    engine.set_hot_threshold(1);
    engine.set_cache_limits(2, 100);

    assert!(dispatch(&mut engine, &mut state, 1));
    assert!(dispatch(&mut engine, &mut state, 2));
    assert_eq!(engine.cached_blocks(), 2);
    assert_eq!(engine.compiled_functions(), 2);

    // A third distinct block hits the entry cap: caches are dropped, the
    // module is rebuilt, and this dispatch falls back to the interpreter.
    assert!(!dispatch(&mut engine, &mut state, 3));
    assert_eq!(shared.resets.load(Ordering::Acquire), 1);
    assert_eq!(engine.module_rebuilds(), 1);
    assert_eq!(engine.cached_blocks(), 0);
    assert_eq!(engine.compiled_functions(), 0);
    assert_eq!(state.executed.len(), 2);

    // The next dispatch compiles into the fresh module and executes it.
    assert!(dispatch(&mut engine, &mut state, 3));
    assert_eq!(engine.cached_blocks(), 1);
    assert_eq!(engine.compiled_functions(), 1);
    assert_eq!(state.executed.len(), 3);
    assert_eq!(state.executed[2] >> 32, 1, "executed a stale code pointer");
}

#[test]
fn jit_function_limit_rebuilds_even_after_invalidations() {
    let shared = Arc::new(BackendShared::default());
    let mut engine = new_engine(&shared);
    let mut state = FakeState {
        executed: Vec::new(),
    };
    engine.set_hot_threshold(1);
    engine.set_cache_limits(100, 2);

    assert!(dispatch(&mut engine, &mut state, 1));
    assert_eq!(engine.compiled_functions(), 1);
    // Cache invalidation drops blocks but does not discard finalized code.
    engine.invalidate_all();
    assert_eq!(shared.resets.load(Ordering::Acquire), 0);
    assert_eq!(engine.cached_blocks(), 0);
    assert_eq!(engine.compiled_functions(), 1);
    assert_eq!(engine.stats().2, 1, "invalidate_all bumps invalidations");
    assert_eq!(
        engine.module_rebuilds(),
        0,
        "no module rebuild on invalidate_all"
    );

    assert!(dispatch(&mut engine, &mut state, 1));
    assert_eq!(engine.compiled_functions(), 2);

    // Compiling another block would exceed the per-module function cap.
    assert!(!dispatch(&mut engine, &mut state, 2));
    assert_eq!(shared.resets.load(Ordering::Acquire), 1);
    assert_eq!(engine.module_rebuilds(), 1);
    assert_eq!(engine.compiled_functions(), 0);

    assert!(dispatch(&mut engine, &mut state, 2));
    assert_eq!(state.executed.last().copied().unwrap() >> 32, 1);
}

#[test]
fn cold_block_entries_are_bounded_too() {
    let shared = Arc::new(BackendShared::default());
    let mut engine = new_engine(&shared);
    let mut state = FakeState {
        executed: Vec::new(),
    };
    engine.set_hot_threshold(4);
    engine.set_cache_limits(2, 100);

    assert!(!dispatch(&mut engine, &mut state, 1));
    assert!(!dispatch(&mut engine, &mut state, 1));
    assert!(!dispatch(&mut engine, &mut state, 2));
    assert_eq!(engine.cached_blocks(), 2);
    assert_eq!(shared.resets.load(Ordering::Acquire), 0);

    // Cold entries are evicted to make room instead of rebuilding the module.
    assert!(!dispatch(&mut engine, &mut state, 3));
    assert_eq!(shared.resets.load(Ordering::Acquire), 0);
    assert_eq!(engine.module_rebuilds(), 0);
    assert_eq!(engine.cached_blocks(), 1);
    assert!(state.executed.is_empty());

    assert!(!dispatch(&mut engine, &mut state, 3));
    assert_eq!(engine.cached_blocks(), 1);
}

#[test]
fn cold_eviction_preserves_compiled_blocks() {
    let shared = Arc::new(BackendShared::default());
    let mut engine = new_engine(&shared);
    let mut state = FakeState {
        executed: Vec::new(),
    };
    engine.set_cache_limits(3, 100);
    engine.set_hot_threshold(2);

    assert!(!dispatch(&mut engine, &mut state, 1));
    assert!(dispatch(&mut engine, &mut state, 1));
    assert_eq!(engine.compiled_functions(), 1);

    engine.set_hot_threshold(8);
    assert!(!dispatch(&mut engine, &mut state, 2));
    assert!(!dispatch(&mut engine, &mut state, 3));
    assert!(!dispatch(&mut engine, &mut state, 4));
    assert_eq!(shared.resets.load(Ordering::Acquire), 0);
    assert_eq!(engine.module_rebuilds(), 0);
    assert_eq!(engine.compiled_functions(), 1);
    assert_eq!(engine.cached_blocks(), 2);
    assert!(dispatch(&mut engine, &mut state, 1));
    assert_eq!(state.executed.len(), 2);
}

#[test]
fn backend_compile_failure_falls_back_and_retries() {
    let shared = Arc::new(BackendShared::default());
    shared.fail_compile.store(true, Ordering::Release);
    let mut engine = new_engine(&shared);
    let mut state = FakeState {
        executed: Vec::new(),
    };
    engine.set_hot_threshold(1);

    assert!(!dispatch(&mut engine, &mut state, 1));
    assert_eq!(engine.fallback_count(), 1);
    assert_eq!(engine.compiled_functions(), 0);
    assert!(state.executed.is_empty());

    shared.fail_compile.store(false, Ordering::Release);
    assert!(dispatch(&mut engine, &mut state, 1));
    assert_eq!(engine.fallback_count(), 1);
    assert_eq!(engine.compiled_functions(), 1);
    assert_eq!(state.executed.len(), 1);
}
