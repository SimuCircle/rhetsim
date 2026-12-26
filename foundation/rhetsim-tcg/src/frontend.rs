//! TcgFrontend — guest-ISA translation frontend.

use crate::host_backend::TcgHostBackend;
use crate::ir::{CompiledBlock, TcgBlock};

/// A guest instruction-set frontend.
///
/// The frontend owns the guest state layout, the translation-block key and the
/// calling convention used to execute a compiled block. It lowers guest
/// instructions into the shared IR (currently a Cranelift `Function`).
pub trait TcgFrontend {
    type State;
    type Context;
    type Key: Copy + Eq + std::hash::Hash;

    fn arch_name(&self) -> &'static str;

    /// Slot in the engine's direct-mapped fast TB cache.
    fn cache_index(key: &Self::Key) -> usize;

    /// Guest PC for a block key; used for ranged invalidation when the
    /// frontend supports it.
    fn key_pc(_key: &Self::Key) -> u64 {
        0
    }

    /// Translate the block selected by `key` into host-neutral IR.
    fn translate<B: TcgHostBackend>(
        &mut self,
        backend: &mut B,
        key: Self::Key,
        fetch: &dyn Fn(u64) -> Result<u64, (u64, u64)>,
    ) -> Option<TcgBlock>;

    /// Execute a compiled block. The frontend owns the native ABI.
    fn execute(&self, block: &CompiledBlock, state: &mut Self::State, context: &mut Self::Context);

    /// Hook called when the engine drops every cached block (invalidation or
    /// host-module rebuild). Frontends with chaining tables bump their
    /// generation and release per-block chain slots here.
    fn on_code_invalidated(&mut self) {}

    /// Hook called when only a guest PC range of cached blocks was dropped.
    /// Frontends with chaining tables must ensure stale slots no longer chain
    /// while preserving slots owned by surviving blocks.
    fn on_code_range_invalidated(&mut self) {
        self.on_code_invalidated();
    }
}
