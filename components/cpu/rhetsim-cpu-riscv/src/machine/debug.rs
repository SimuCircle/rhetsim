//! Diagnostic accessors and JIT statistics for the RISC-V CPU.

use crate::machine::state::RiscvCpu;

impl RiscvCpu {
    pub fn pc(&self) -> u64 {
        self.pc
    }
    pub fn reg(&self, idx: usize) -> u64 {
        self.regs[idx]
    }

    /// Floating-point register bit pattern (NaN-boxed for single precision).
    pub fn freg(&self, idx: usize) -> u64 {
        self.fregs[idx]
    }

    /// Read guest physical memory. Intended for tests and diagnostics; normal
    /// data access goes through the MMU and the bus.
    pub fn read_phys(&self, addr: u64, size: usize) -> u64 {
        self.phys_read(addr, size)
    }

    /// JIT counters `(compiled blocks, executions, invalidations, fallbacks)`
    /// when the JIT is enabled.
    pub fn jit_stats(&self) -> Option<(u64, u64, u64, u64)> {
        self.jit.as_ref().map(|jit| {
            let (compiles, executions, invalidations) = jit.stats();
            (compiles, executions, invalidations, jit.fallback_count())
        })
    }
    pub fn set_reg(&mut self, idx: usize, val: u64) {
        if idx != 0 && idx < 32 {
            self.regs[idx] = val;
        }
    }
    pub fn is_halted(&self) -> bool {
        self.halted
    }
    pub fn insn_count(&self) -> u64 {
        self.insn_count
    }
}

impl Drop for RiscvCpu {
    fn drop(&mut self) {
        if std::env::var_os("RHETSIM_JIT_STATS").is_none() {
            return;
        }
        let (compiles, executions, invalidations) =
            self.jit.as_ref().map(|j| j.stats()).unwrap_or((0, 0, 0));
        let compile_ns = self
            .jit
            .as_ref()
            .map(|jit| jit.compile_time_ns())
            .unwrap_or(0);
        let (fast_hits, fast_misses) = self
            .jit
            .as_ref()
            .map(|jit| jit.cache_stats())
            .unwrap_or((0, 0));
        let hot_threshold = self
            .jit
            .as_ref()
            .map(|jit| jit.hot_threshold())
            .unwrap_or(0);
        let tier_skips = self.jit.as_ref().map(|jit| jit.tier_skips()).unwrap_or(0);
        eprintln!(
            "jit-stats hart={} execs={} compiles={} invalidations={} \
             compile_ms={:.1} avg_compile_us={:.1} fast_hits={} fast_misses={} \
             hot={} tier_skips={} slow_loads={} slow_stores={} sfence={} satp={}",
            self.csr.mhartid,
            executions,
            compiles,
            invalidations,
            compile_ns as f64 / 1_000_000.0,
            compile_ns as f64 / compiles.max(1) as f64 / 1_000.0,
            fast_hits,
            fast_misses,
            hot_threshold,
            tier_skips,
            self.slow_loads,
            self.slow_stores,
            self.sfence_count,
            self.satp_writes
        );
    }
}
