//! Production fast-TLB validation, permission and epoch-invalidation tests.

#[path = "../../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::boot::MachineCoreControl;
use rhetsim_core::bus::mem_bus::{MemBus, OverlapPolicy};
use rhetsim_core::checker::{CheckerMode, MemChecker};
use rhetsim_core::mem::{MemAccessKind, MemAttrs, MemTarget};
use rhetsim_core::security::{MemSecurity, SecurityWorld};
use rhetsim_cpu_riscv::{RiscvCpu, RiscvCpuType};
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

fn lui(rd: u32, imm: u32) -> u32 {
    (imm << 12) | (rd << 7) | 0x37
}

fn ld(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (3 << 12) | (rd << 7) | 0x03
}

fn sd(rs2: u32, rs1: u32, imm: i32) -> u32 {
    let u = imm as u32;
    (((u >> 5) & 0x7F) << 25) | (rs2 << 20) | (rs1 << 15) | (3 << 12) | ((u & 0x1F) << 7) | 0x23
}

fn bne(rs1: u32, rs2: u32, imm: i32) -> u32 {
    let u = imm as u32;
    (((u >> 12) & 1) << 31)
        | (((u >> 5) & 0x3F) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (1 << 12)
        | (((u >> 1) & 0xF) << 8)
        | (((u >> 11) & 1) << 7)
        | 0x63
}

fn jal_zero(imm: i32) -> u32 {
    let u = imm as u32;
    (((u >> 20) & 1) << 31)
        | (((u >> 1) & 0x3FF) << 21)
        | (((u >> 11) & 1) << 20)
        | (((u >> 12) & 0xFF) << 12)
        | 0x6F
}

fn ecall() -> u32 {
    0x0000_0073
}

fn code_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn build_cpu(
    name: &str,
    dram: &Arc<Dram>,
    bus: Arc<MemBus>,
    with_direct: bool,
    jit: bool,
) -> RiscvCpu {
    let mut cpu = RiscvCpu::with_bus_type(name, bus, 0, RiscvCpuType::default());
    cpu.set_jit_enabled(jit);
    cpu.set_jit_hot_threshold(1);
    cpu.csr_mut().pmpaddr[0] = (1 << 54) - 1;
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    if with_direct {
        let (ptr, base, size) = dram.host_info();
        MachineCoreControl::set_direct_memory(&mut cpu, ptr, base, size);
    }
    cpu
}

fn rw_bus(dram: &Arc<Dram>) -> MemBus {
    let mut bus = MemBus::new("fast-tlb-bus");
    bus.map(
        Arc::clone(dram) as Arc<dyn MemTarget>,
        0,
        MemAttrs::rw(),
        None,
    )
    .expect("map dram");
    bus
}

/// A hot load/store loop must hit the inline fast path when direct memory is
/// armed and fall back to the slow helpers when it is not.
#[test]
fn fast_tlb_reduces_slow_memory_helpers_for_direct_ram() {
    let program = [
        lui(5, 2),       // x5 = 0x2000
        addi(4, 0, 0),   // x4 = 0
        addi(2, 0, 0),   // counter
        addi(3, 0, 200), // limit
        ld(4, 5, 0),     // loop: load
        addi(4, 4, 5),
        sd(4, 5, 0), // store
        addi(2, 2, 1),
        bne(2, 3, -16), // back to ld
        ecall(),
    ];

    let run = |with_direct: bool| {
        let dram = Arc::new(Dram::with_base("fast-tlb-ram", 0x4000, 0));
        dram.write_bytes(0, &code_bytes(&program)).unwrap();
        let bus = Arc::new(rw_bus(&dram));
        let mut cpu = build_cpu("fast-tlb", &dram, bus, with_direct, true);
        cpu.set_pc(0);
        cpu.exec(1_000_000).expect("run");
        assert!(cpu.is_halted(), "program should halt");
        assert_eq!(cpu.reg(4), 200 * 5);
        assert_eq!(cpu.phys_read(0x2000, 8), 200 * 5);
        let (compiles, executions, _, _) = cpu.jit_stats().expect("JIT engine");
        assert!(compiles > 0 && executions > 0, "JIT should execute");
        cpu.slow_memory_counts()
    };

    let (fast_loads, fast_stores) = run(true);
    let (slow_loads, slow_stores) = run(false);
    assert!(
        fast_loads <= 8 && fast_stores <= 8,
        "direct fast TLB should serve the loop: loads={fast_loads} stores={fast_stores}"
    );
    assert!(
        slow_loads >= 150 && slow_stores >= 150,
        "without a direct handle every memory op must take the slow helper: loads={slow_loads} stores={slow_stores}"
    );
}

/// A read-only mapping must allow the fast load path but reject the fast store
/// path; the store must reach the slow helper and raise a store access fault.
#[test]
fn readonly_mapping_blocks_fast_store() {
    let dram = Arc::new(Dram::with_base("fast-tlb-ro", 0x4000, 0));
    let program = [lui(5, 2), addi(6, 0, 0x55), sd(6, 5, 0), ecall()];
    dram.write_bytes(0, &code_bytes(&program)).unwrap();
    dram.write_bytes(0x2000, &0x1122_3344_5566_7788u64.to_le_bytes())
        .unwrap();
    let mut bus = MemBus::new("fast-tlb-ro-bus");
    bus.map(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        0,
        MemAttrs::ro(),
        None,
    )
    .expect("map ro dram");

    let mut cpu = build_cpu("fast-tlb-ro", &dram, Arc::new(bus), true, true);
    cpu.set_pc(0);
    cpu.exec(1_000).expect("run");
    assert!(cpu.is_halted(), "store fault should halt at mtvec 0");
    assert_eq!(cpu.csr().mcause, 7, "store access fault");
    assert_eq!(cpu.phys_read(0x2000, 8), 0x1122_3344_5566_7788);
    let (_, slow_stores) = cpu.slow_memory_counts();
    assert!(
        slow_stores >= 1,
        "read-only fast store must fall back to the slow helper"
    );
}

/// Fast loads are still allowed on a read-only mapping.
#[test]
fn readonly_mapping_allows_fast_load() {
    let dram = Arc::new(Dram::with_base("fast-tlb-roload", 0x4000, 0));
    let program = [lui(5, 2), addi(4, 0, 0), addi(2, 0, 0), addi(3, 0, 64)];
    let loop_words = [ld(4, 5, 0), addi(2, 2, 1), bne(2, 3, -8), ecall()];
    let mut words = program.to_vec();
    words.extend_from_slice(&loop_words);
    dram.write_bytes(0, &code_bytes(&words)).unwrap();
    dram.write_bytes(0x2000, &0xCAFE_BABEu32.to_le_bytes())
        .unwrap();
    let mut bus = MemBus::new("fast-tlb-roload-bus");
    bus.map(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        0,
        MemAttrs::ro(),
        None,
    )
    .expect("map ro dram");

    let mut cpu = build_cpu("fast-tlb-roload", &dram, Arc::new(bus), true, true);
    cpu.set_pc(0);
    cpu.exec(10_000).expect("run");
    assert!(cpu.is_halted());
    assert_eq!(cpu.reg(4), 0xCAFE_BABE);
    let (slow_loads, _) = cpu.slow_memory_counts();
    assert!(
        slow_loads <= 8,
        "read-only load loop should use the fast TLB: slow_loads={slow_loads}"
    );
}

/// Enabling the MemBus checker bumps the mapping epoch and forces the CPU to
/// flush cached fast entries; subsequent accesses fall back to slow helpers.
#[test]
fn checker_enable_epoch_flushes_fast_tlb() {
    let dram = Arc::new(Dram::with_base("fast-tlb-epoch", 0x4000, 0));
    let program = [
        lui(5, 2), // 0x2000
        addi(4, 0, 0),
        addi(2, 0, 0),
        addi(3, 0, 16),
        ld(4, 5, 0), // pc 0x10
        addi(4, 4, 1),
        sd(4, 5, 0),
        addi(2, 2, 1),
        bne(2, 3, -16),
        jal_zero(0), // pc 0x20: park here until budget ends
    ];
    dram.write_bytes(0, &code_bytes(&program)).unwrap();
    let bus = Arc::new(rw_bus(&dram));
    let mut cpu = build_cpu("fast-tlb-epoch", &dram, Arc::clone(&bus), true, true);

    cpu.set_pc(0);
    cpu.exec(512).expect("phase 1");
    assert_eq!(cpu.reg(4), 16);
    assert!(cpu.pc() == 0x24, "loop should end at the self-spin");
    let (loads_before, stores_before) = cpu.slow_memory_counts();
    assert!(
        loads_before <= 8 && stores_before <= 8,
        "phase 1 should hit the fast TLB: loads={loads_before} stores={stores_before}"
    );

    let epoch_before = bus.mapping_epoch();
    bus.set_checker(Arc::new(MemChecker::new(CheckerMode::Warn)));
    assert!(bus.mapping_epoch() > epoch_before);

    dram.write_bytes(0x2000, &0u64.to_le_bytes()).unwrap();
    cpu.set_reg(2, 0);
    cpu.set_reg(4, 0);
    cpu.set_pc(0);
    cpu.exec(512).expect("phase 2");
    assert_eq!(cpu.reg(4), 16);
    let (loads_after, stores_after) = cpu.slow_memory_counts();
    assert!(
        loads_after - loads_before >= 16 && stores_after - stores_before >= 16,
        "checker policy change must flush cached fast entries: loads={loads_after} stores={stores_after}"
    );
}

/// MemBus full-page validation rejects unsafe mappings and returns the host
/// page address only for a matching direct backing.
#[test]
fn mem_bus_direct_page_validation() {
    let dram = Arc::new(Dram::with_base("direct-page", 0x1000, 0));
    let direct = dram.enable_mttcg_raw().expect("dram direct handle");
    let host = direct.ptr() as u64;

    let mut bus = MemBus::new("direct-page-bus");
    bus.map(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        0,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    assert_eq!(
        bus.direct_page_host_addr(direct, 0, MemAccessKind::Read, 7, SecurityWorld::Normal),
        Some(host)
    );
    assert_eq!(
        bus.direct_page_host_addr(direct, 0, MemAccessKind::Write, 7, SecurityWorld::Normal),
        Some(host)
    );

    // Partial page (mapping ends before the page is fully covered).
    let half = Arc::new(Dram::with_base("half", 0x800, 0));
    let half_direct = half.enable_mttcg_raw().unwrap();
    let mut half_bus = MemBus::new("half-bus");
    half_bus
        .map(half as Arc<dyn MemTarget>, 0, MemAttrs::rw(), None)
        .unwrap();
    assert_eq!(
        half_bus.direct_page_host_addr(
            half_direct,
            0,
            MemAccessKind::Read,
            0,
            SecurityWorld::Normal
        ),
        None
    );

    // Wrong direct handle (same size/base, different backing allocation).
    let other = Arc::new(Dram::with_base("other", 0x1000, 0));
    let other_direct = other.enable_mttcg_raw().unwrap();
    assert_eq!(
        bus.direct_page_host_addr(
            other_direct,
            0,
            MemAccessKind::Read,
            7,
            SecurityWorld::Normal
        ),
        None
    );

    let check = |attrs: MemAttrs,
                 initiator: u32,
                 world: SecurityWorld,
                 kind: MemAccessKind|
     -> Option<u64> {
        let mut b = MemBus::new("attrs-bus");
        b.map(Arc::clone(&dram) as Arc<dyn MemTarget>, 0, attrs, None)
            .unwrap();
        b.direct_page_host_addr(direct, 0, kind, initiator, world)
    };

    let mut attrs = MemAttrs::rw();
    attrs.writable = false;
    assert_eq!(
        check(attrs, 7, SecurityWorld::Normal, MemAccessKind::Read),
        Some(host)
    );
    assert_eq!(
        check(attrs, 7, SecurityWorld::Normal, MemAccessKind::Write),
        None
    );

    let mut attrs = MemAttrs::rw();
    attrs.readable = false;
    assert_eq!(
        check(attrs, 7, SecurityWorld::Normal, MemAccessKind::Read),
        None
    );
    assert_eq!(
        check(attrs, 7, SecurityWorld::Normal, MemAccessKind::Write),
        Some(host)
    );

    let mut attrs = MemAttrs::rw();
    attrs.cacheable = false;
    assert_eq!(
        check(attrs, 7, SecurityWorld::Normal, MemAccessKind::Read),
        None
    );

    let mut attrs = MemAttrs::rw();
    attrs.security = MemSecurity::Secure;
    assert_eq!(
        check(attrs, 7, SecurityWorld::Normal, MemAccessKind::Read),
        None
    );
    assert_eq!(
        check(attrs, 7, SecurityWorld::Secure, MemAccessKind::Read),
        Some(host)
    );
    assert_eq!(
        check(attrs, 7, SecurityWorld::Root, MemAccessKind::Read),
        Some(host)
    );

    let mut attrs = MemAttrs::rw();
    attrs.security = MemSecurity::Realm;
    assert_eq!(
        check(attrs, 7, SecurityWorld::Secure, MemAccessKind::Read),
        None
    );
    assert_eq!(
        check(attrs, 7, SecurityWorld::Realm, MemAccessKind::Read),
        Some(host)
    );

    // Initiator visibility filter.
    let mut b = MemBus::new("visibility-bus");
    b.map(
        Arc::clone(&dram) as Arc<dyn MemTarget>,
        0,
        MemAttrs::rw(),
        Some(vec![7]),
    )
    .unwrap();
    assert_eq!(
        b.direct_page_host_addr(direct, 0, MemAccessKind::Read, 8, SecurityWorld::Normal),
        None
    );
    assert_eq!(
        b.direct_page_host_addr(direct, 0, MemAccessKind::Read, 7, SecurityWorld::Normal),
        Some(host)
    );

    // Checker, shadow overlap policy, and dynamic mappings.
    let epoch = bus.mapping_epoch();
    bus.set_checker(Arc::new(MemChecker::new(CheckerMode::Warn)));
    assert!(bus.mapping_epoch() > epoch);
    assert_eq!(
        bus.direct_page_host_addr(direct, 0, MemAccessKind::Read, 7, SecurityWorld::Normal),
        None
    );

    let mut shadow = MemBus::new("shadow-bus");
    shadow
        .map(
            Arc::clone(&dram) as Arc<dyn MemTarget>,
            0,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
    shadow.set_overlap_policy(OverlapPolicy::Shadow);
    assert_eq!(
        shadow.direct_page_host_addr(direct, 0, MemAccessKind::Read, 7, SecurityWorld::Normal),
        None
    );

    let dyn_dram = Arc::new(Dram::with_base("dyn-direct", 0x1000, 0x10000));
    let dyn_direct = dyn_dram.enable_mttcg_raw().unwrap();
    let dyn_target = Arc::clone(&dyn_dram) as Arc<dyn MemTarget>;
    let dyn_bus = MemBus::new("dyn-bus");
    let epoch = dyn_bus.mapping_epoch();
    dyn_bus
        .map_dynamic(dyn_target.clone(), 0x10000, MemAttrs::rw(), None)
        .unwrap();
    assert!(dyn_bus.mapping_epoch() > epoch);
    assert_eq!(
        dyn_bus.direct_page_host_addr(
            dyn_direct,
            0x10000,
            MemAccessKind::Read,
            7,
            SecurityWorld::Normal
        ),
        Some(dyn_direct.ptr() as u64)
    );
    let epoch = dyn_bus.mapping_epoch();
    dyn_bus.unmap_dynamic(0x10000).unwrap();
    assert!(dyn_bus.mapping_epoch() > epoch);
    assert_eq!(
        dyn_bus.direct_page_host_addr(
            dyn_direct,
            0x10000,
            MemAccessKind::Read,
            7,
            SecurityWorld::Normal
        ),
        None
    );

    // Dynamic mapping at a guest address that does not match the direct
    // backing's guest base must not be accepted either.
    dyn_bus
        .map_dynamic(dyn_target, 0x20000, MemAttrs::rw(), None)
        .unwrap();
    assert_eq!(
        dyn_bus.direct_page_host_addr(
            dyn_direct,
            0x20000,
            MemAccessKind::Read,
            7,
            SecurityWorld::Normal
        ),
        None
    );
}

/// The interpreter path also uses the validated direct-memory fast TLB for
/// fetch/load/store while keeping MMU/PMP/mapping checks and fallbacks intact.
#[test]
fn interpreter_direct_path_load_store_roundtrip() {
    let dram = Arc::new(Dram::with_base("interp-direct-ram", 0x4000, 0));
    let program = [
        lui(5, 2), // x5 = 0x2000
        addi(6, 0, 0x33),
        sd(6, 5, 0),   // store direct
        ld(4, 5, 0),   // load back through direct path
        addi(2, 0, 0), // loop counter
        addi(3, 0, 64),
        ld(7, 5, 0), // hot loop load
        addi(2, 2, 1),
        bne(2, 3, -8),
        ecall(),
    ];
    dram.write_bytes(0, &code_bytes(&program)).unwrap();
    let bus = Arc::new(rw_bus(&dram));
    let mut cpu = build_cpu("interp-direct", &dram, bus, true, false);
    cpu.set_pc(0);
    cpu.exec(100_000).expect("run");
    assert!(cpu.is_halted(), "program should halt");
    assert_eq!(cpu.reg(4), 0x33);
    assert_eq!(cpu.reg(7), 0x33);
    assert_eq!(cpu.phys_read(0x2000, 8), 0x33);
}
