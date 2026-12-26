//! TcgEngine — translation-block cache, tiering and dispatch.
//!
//! The engine owns the block cache, the hotness counters and the dispatch
//! loop. Frontends provide guest translation; host backends compile the IR.

use crate::frontend::TcgFrontend;
use crate::host_backend::TcgHostBackend;
use crate::ir::CompiledBlock;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::time::Instant;

/// Number of slots in the direct-mapped fast TB cache.
const FAST_TB_CACHE_SIZE: usize = 1 << 14;

/// Default maximum number of translation-block cache entries before the
/// engine drops all cached blocks and rebuilds its host JIT module.
pub const MAX_TB_ENTRIES: usize = 32768;
/// Default maximum number of finalized functions in one host JIT module.
/// Reaching it also rebuilds the module so finalized code is reclaimed.
pub const MAX_JIT_FUNCTIONS: usize = 32768;
/// Default JIT tiering threshold (interpreter visits before compilation).
pub const DEFAULT_HOT_THRESHOLD: u32 = 256;

#[derive(Clone, Copy)]
struct FastTbEntry<K: Copy, B: Copy> {
    key: K,
    block: B,
}

enum BlockEntry<B> {
    Cold(u32),
    Compiled(B),
}

/// A small FxHash-style hasher for the block map.
#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add(&mut self, value: u64) {
        self.hash = (self.hash.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.add(u64::from(byte));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

type BlockMap<K, B> = HashMap<K, BlockEntry<B>, BuildHasherDefault<FxHasher>>;

/// Result of a bounded single-block dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundedOutcome {
    /// The block ran to its exit.
    Executed,
    /// The block is hot and compiled, but longer than the remaining budget.
    TooLarge,
    /// The caller should interpret a step (cold block, translation fallback,
    /// or a cache module rebuild).
    Deferred,
}

pub struct TcgEngine<F: TcgFrontend, B: TcgHostBackend> {
    frontend: F,
    backend: B,
    blocks: BlockMap<F::Key, CompiledBlock>,
    fast_tb_cache: Vec<Option<FastTbEntry<F::Key, CompiledBlock>>>,
    fast_hits: u64,
    fast_misses: u64,
    compile_ns: u64,
    compiles: u64,
    executions: u64,
    invalidations: u64,
    fallbacks: u64,
    /// Executions a block start must see before it is compiled. `1` keeps the
    /// compile-on-first-execution behavior.
    hot_threshold: u32,
    /// Executions that ran in the interpreter because the block was still cold.
    tier_skips: u64,
    max_tb_entries: usize,
    max_jit_functions: usize,
    module_functions: usize,
    module_rebuilds: u64,
}

// SAFETY: `CompiledBlock` stores only a code pointer handed out by the host
// backend's JIT module, which is `Send + Sync`; mutation is serialized behind
// `&mut self`, and `&self` access only reads counters or immutable state.
unsafe impl<F, B> Send for TcgEngine<F, B>
where
    F: TcgFrontend + Send,
    F::Key: Send + Sync,
    B: TcgHostBackend + Send + Sync,
{
}

// SAFETY: see the `Send` justification; shared access exposes only counters
// and the frontend/backend immutable views. `F::Key` is part of the block map
// and fast cache, so it must also be `Send + Sync` for shared access.
unsafe impl<F, B> Sync for TcgEngine<F, B>
where
    F: TcgFrontend + Send + Sync,
    F::Key: Send + Sync,
    B: TcgHostBackend + Send + Sync,
{
}

impl<F: TcgFrontend, B: TcgHostBackend> TcgEngine<F, B> {
    pub fn new(frontend: F, backend: B) -> Self {
        Self {
            frontend,
            backend,
            blocks: BlockMap::default(),
            fast_tb_cache: vec![None; FAST_TB_CACHE_SIZE],
            fast_hits: 0,
            fast_misses: 0,
            compile_ns: 0,
            compiles: 0,
            executions: 0,
            invalidations: 0,
            fallbacks: 0,
            hot_threshold: DEFAULT_HOT_THRESHOLD,
            tier_skips: 0,
            max_tb_entries: MAX_TB_ENTRIES,
            max_jit_functions: MAX_JIT_FUNCTIONS,
            module_functions: 0,
            module_rebuilds: 0,
        }
    }

    pub fn frontend(&self) -> &F {
        &self.frontend
    }

    pub fn frontend_mut(&mut self) -> &mut F {
        &mut self.frontend
    }

    pub fn host_backend(&self) -> &B {
        &self.backend
    }

    /// (compiled blocks, block executions, cache invalidations)
    pub fn stats(&self) -> (u64, u64, u64) {
        (self.compiles, self.executions, self.invalidations)
    }

    /// Account block executions performed through a chained dispatch path.
    pub fn add_executions(&mut self, count: u64) {
        self.executions = self.executions.saturating_add(count);
    }

    /// (fast-cache hits, fast-cache misses)
    pub fn cache_stats(&self) -> (u64, u64) {
        (self.fast_hits, self.fast_misses)
    }

    /// Total time spent in block compilation, in nanoseconds.
    pub fn compile_time_ns(&self) -> u64 {
        self.compile_ns
    }

    pub fn hot_threshold(&self) -> u32 {
        self.hot_threshold
    }

    pub fn tier_skips(&self) -> u64 {
        self.tier_skips
    }

    pub fn set_hot_threshold(&mut self, threshold: u32) {
        self.hot_threshold = threshold;
        // Restart tiering counters but keep already-compiled blocks.
        self.blocks
            .retain(|_, entry| matches!(entry, BlockEntry::Compiled(_)));
    }

    /// Number of block-compilation attempts that had to fall back to the
    /// interpreter (for example, on an unsupported instruction).
    pub fn fallback_count(&self) -> u64 {
        self.fallbacks
    }

    /// Number of cached translation-block entries (compiled or cold).
    pub fn cached_blocks(&self) -> usize {
        self.blocks.len()
    }

    /// Number of finalized functions currently held by the host JIT module.
    pub fn compiled_functions(&self) -> usize {
        self.module_functions
    }

    /// Number of times the engine replaced (and freed) its host JIT module.
    pub fn module_rebuilds(&self) -> u64 {
        self.module_rebuilds
    }

    /// Lower or raise the block/functions cache limits (used by tests to
    /// exercise eviction without allocating large programs).
    pub fn set_cache_limits(&mut self, max_tb_entries: usize, max_jit_functions: usize) {
        self.max_tb_entries = max_tb_entries.max(1);
        self.max_jit_functions = max_jit_functions.max(1);
    }

    /// Drop cached blocks whose guest PC lies in `[start, end)`. Surviving
    /// blocks, their host code and the fast cache entries for other PCs stay
    /// intact; matching fast-cache slots are cleared and the frontend is
    /// notified so chain slots pointing at dropped blocks are invalidated.
    pub fn invalidate_pc_range(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let before = self.blocks.len();
        self.blocks.retain(|key, _| {
            let pc = F::key_pc(key);
            !(pc >= start && pc < end)
        });
        if self.blocks.len() == before {
            return;
        }
        for slot in self.fast_tb_cache.iter_mut() {
            if let Some(entry) = slot {
                let pc = F::key_pc(&entry.key);
                if pc >= start && pc < end {
                    *slot = None;
                }
            }
        }
        self.invalidations += 1;
        self.frontend.on_code_range_invalidated();
    }

    /// Drop every cached block without replacing the host JIT module.
    ///
    /// This bumps the `invalidations` counter (also reported by `stats`) but
    /// leaves `module_rebuilds` and `compiled_functions` unchanged, because
    /// finalized host code memory is still held by the current module. The
    /// module is only freed and replaced by `rebuild_module` when a cache
    /// limit is reached; `invalidate_all` is intended for code changes that
    /// only require re-translating guest blocks.
    pub fn invalidate_all(&mut self) {
        self.invalidations += 1;
        self.blocks.clear();
        self.fast_tb_cache.fill(None);
        self.frontend.on_code_invalidated();
    }

    /// Drop every cached block and replace the host JIT module so finalized
    /// code memory is reclaimed. Callers execute the current instruction in
    /// the interpreter and recompile on a later dispatch.
    fn rebuild_module(&mut self) {
        self.invalidations += 1;
        self.module_rebuilds += 1;
        self.blocks.clear();
        self.fast_tb_cache.fill(None);
        self.module_functions = 0;
        self.backend.reset_module();
        self.frontend.on_code_invalidated();
    }

    /// Evict cold (not yet compiled) block entries so cold-code churn does
    /// not discard hot compiled translations or rebuild the JIT module.
    /// Returns true when at least one entry was removed.
    fn evict_cold_entries(&mut self) -> bool {
        let before = self.blocks.len();
        self.blocks
            .retain(|_, entry| matches!(entry, BlockEntry::Compiled(_)));
        self.blocks.len() < before
    }

    /// Run one translation block selected by `key`.
    ///
    /// Returns `false` when the block is still cold and the caller should run
    /// the interpreter instead, or when translation fell back.
    pub fn execute(
        &mut self,
        state: &mut F::State,
        context: &mut F::Context,
        key: F::Key,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> bool {
        self.execute_bounded(state, context, key, fetch, u64::MAX)
    }

    /// Run one translation block only when it fits within `max_insns`.
    ///
    /// Returns `false` when the block could not be executed; callers fall back
    /// to the interpreter for this step. This keeps JIT execution within exact
    /// `ExecutionBackend::exec` pseudo-time budgets.
    pub fn execute_bounded(
        &mut self,
        state: &mut F::State,
        context: &mut F::Context,
        key: F::Key,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
        max_insns: u64,
    ) -> bool {
        self.execute_bounded_outcome(state, context, key, fetch, max_insns)
            == BoundedOutcome::Executed
    }

    /// Like [`Self::execute_bounded`] but reports why a block did not run.
    ///
    /// A batched runner uses [`BoundedOutcome::TooLarge`] to end its slice at
    /// the current TB boundary instead of interpreting the tail of a hot block
    /// one instruction at a time.
    pub fn execute_bounded_outcome(
        &mut self,
        state: &mut F::State,
        context: &mut F::Context,
        key: F::Key,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
        max_insns: u64,
    ) -> BoundedOutcome {
        match self.resolve_block(key, fetch) {
            Ok(block) => {
                if block.insn_count > max_insns {
                    return BoundedOutcome::TooLarge;
                }
                self.executions += 1;
                self.frontend.execute(&block, state, context);
                BoundedOutcome::Executed
            }
            Err(outcome) => outcome,
        }
    }

    /// Resolve a key to a compiled block (cache hit, compile, or tiering
    /// decision) without executing it. Used by chained dispatch and shared
    /// with [`Self::execute_bounded_outcome`].
    pub fn resolve_block(
        &mut self,
        key: F::Key,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Result<CompiledBlock, BoundedOutcome> {
        let index = F::cache_index(&key) & (FAST_TB_CACHE_SIZE - 1);

        enum Lookup<B> {
            Hit(B, bool),
            UpdateCold(u32),
            InsertCold,
            Compile { had_cold: bool },
        }

        let block = if let Some(entry) = self.fast_tb_cache[index].filter(|entry| entry.key == key)
        {
            self.fast_hits += 1;
            entry.block
        } else {
            self.fast_misses += 1;
            let lookup = match self.blocks.get(&key) {
                Some(BlockEntry::Compiled(block)) => Lookup::Hit(*block, true),
                Some(BlockEntry::Cold(count)) => {
                    let next = count.saturating_add(1);
                    if next < self.hot_threshold {
                        Lookup::UpdateCold(next)
                    } else {
                        Lookup::Compile { had_cold: true }
                    }
                }
                None => {
                    if self.hot_threshold > 1 {
                        Lookup::InsertCold
                    } else {
                        Lookup::Compile { had_cold: false }
                    }
                }
            };
            match lookup {
                Lookup::Hit(block, from_map) => {
                    if from_map {
                        self.fast_tb_cache[index] = Some(FastTbEntry { key, block });
                    }
                    block
                }
                Lookup::UpdateCold(next) => {
                    if let Some(BlockEntry::Cold(count)) = self.blocks.get_mut(&key) {
                        *count = next;
                    }
                    self.tier_skips += 1;
                    return Err(BoundedOutcome::Deferred);
                }
                Lookup::InsertCold => {
                    if self.blocks.len() >= self.max_tb_entries {
                        self.evict_cold_entries();
                        if self.blocks.len() >= self.max_tb_entries {
                            self.rebuild_module();
                            return Err(BoundedOutcome::Deferred);
                        }
                    }
                    self.blocks.insert(key, BlockEntry::Cold(1));
                    self.tier_skips += 1;
                    return Err(BoundedOutcome::Deferred);
                }
                Lookup::Compile { had_cold } => {
                    if !had_cold && self.blocks.len() >= self.max_tb_entries {
                        self.rebuild_module();
                        return Err(BoundedOutcome::Deferred);
                    }
                    if self.module_functions >= self.max_jit_functions {
                        self.rebuild_module();
                        return Err(BoundedOutcome::Deferred);
                    }
                    if had_cold {
                        self.blocks.remove(&key);
                    }
                    let started = Instant::now();
                    let translated = self.frontend.translate(&mut self.backend, key, fetch);
                    self.compile_ns += started.elapsed().as_nanos() as u64;
                    match translated.and_then(|block| self.backend.compile(block)) {
                        Some(block) => {
                            self.compiles += 1;
                            self.module_functions += 1;
                            self.blocks.insert(key, BlockEntry::Compiled(block));
                            self.fast_tb_cache[index] = Some(FastTbEntry { key, block });
                            block
                        }
                        None => {
                            self.fallbacks += 1;
                            return Err(BoundedOutcome::Deferred);
                        }
                    }
                }
            }
        };
        Ok(block)
    }
}
