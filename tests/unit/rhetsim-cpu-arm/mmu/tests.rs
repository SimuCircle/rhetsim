//! AArch64 Stage-1 4 KiB MMU: walk, permissions, AF/XN, TLB/ASID/TLBI.
use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{AddressTranslator, MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::security::SecurityWorld;
use rhetsim_cpu_arm::cpu::ArmCpu;
use rhetsim_cpu_arm::isa::arch::ExceptionLevel;
use rhetsim_cpu_arm::isa::mmu::{AccessFault, AccessType, ArmMmu, TlbInvalidation};
use rhetsim_cpu_arm::isa::sysreg::*;
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

const PAGE_VALID: u64 = 0b11 | (1 << 10); // valid page + AF, AP=00 (EL1 RW)
const PTE_NG: u64 = 1 << 11;
const PTE_AP_RO: u64 = 1 << 7;
const PTE_AP_EL0: u64 = 1 << 6;
const PTE_UXN: u64 = 1 << 54;
const PTE_PXN: u64 = 1 << 53;
const TCR_HA: u64 = 1 << 39;

const VA: u64 = 0x0000_0000_0040_0123;
const L0: u64 = 0x1000;
const L1: u64 = 0x2000;
const L2: u64 = 0x3000;
const L3: u64 = 0x4000;

fn make_bus(size: usize) -> Arc<MemBus> {
    let dram = Arc::new(Dram::with_base("dram", size, 0));
    let mut bus = MemBus::new("bus");
    bus.map(dram as Arc<dyn MemTarget>, 0, MemAttrs::rw(), None)
        .unwrap();
    Arc::new(bus)
}

fn write_u64(bus: &MemBus, addr: u64, value: u64) {
    bus.write(addr, MemAccessSize::U64, value, 0, SecurityWorld::Normal)
        .unwrap();
}

fn read_u64(bus: &MemBus, addr: u64) -> u64 {
    bus.read(addr, MemAccessSize::U64, 0, SecurityWorld::Normal)
        .unwrap()
}

fn build_4k_tables(bus: &MemBus, leaf: u64) {
    write_u64(bus, L0 + 0 * 8, L1 | 0b11);
    write_u64(bus, L1 + 0 * 8, L2 | 0b11);
    write_u64(bus, L2 + 2 * 8, L3 | 0b11); // VPN2 for VA 0x400000 = 2
    write_u64(bus, L3 + 0 * 8, leaf);
}

fn regs(sctlr: u64, tcr: u64, ttbr0: u64) -> SysRegFile {
    let mut regs = SysRegFile::new();
    regs.sctlr_el1 = sctlr;
    regs.tcr_el1 = tcr;
    regs.ttbr0_el1 = ttbr0;
    regs
}

fn translate_leaf_tcr(
    leaf: u64,
    access: AccessType,
    el: ExceptionLevel,
    tcr: u64,
) -> (Result<u64, AccessFault>, Arc<MemBus>) {
    let bus = make_bus(0x10000);
    build_4k_tables(&bus, leaf);
    let mmu = ArmMmu::new(bus.clone());
    let regs = regs(1, tcr, L0);
    (mmu.translate_state(&regs, el, VA, access), bus)
}

fn translate_leaf(leaf: u64, access: AccessType, el: ExceptionLevel) -> Result<u64, AccessFault> {
    translate_leaf_tcr(leaf, access, el, 16).0
}

#[test]
fn mmu_disabled_identity_and_4k_walk_with_tlb_flush() {
    let bus = make_bus(0x10000);
    build_4k_tables(&bus, 0x6000 | PAGE_VALID | PTE_NG);
    let mmu = ArmMmu::new(bus.clone());

    let disabled = regs(0, 16, L0);
    assert_eq!(
        mmu.translate_state(&disabled, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        VA
    );

    let enabled = regs(1, 16, L0);
    assert_eq!(
        mmu.translate_state(&enabled, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x6123
    );
    assert_eq!(
        mmu.translate_state(&enabled, ExceptionLevel::El1, VA, AccessType::Fetch)
            .unwrap(),
        0x6123
    );

    // TLB hit serves the stale mapping until the ASID is flushed.
    write_u64(&bus, L3, 0x7000 | PAGE_VALID | PTE_NG);
    assert_eq!(
        mmu.translate_state(&enabled, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x6123
    );
    mmu.flush_tlb_asid(0);
    assert_eq!(
        mmu.translate_state(&enabled, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x7123
    );
}

#[test]
fn asid_tags_global_and_tlbi_invalidation() {
    let bus = make_bus(0x10000);
    build_4k_tables(&bus, 0x6000 | PAGE_VALID | PTE_NG);
    let mmu = ArmMmu::new(bus.clone());
    let asid1 = regs(1, 16, L0 | (1 << 48));
    let asid2 = regs(1, 16, L0 | (2 << 48));

    assert_eq!(
        mmu.translate_state(&asid1, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x6123
    );
    write_u64(&bus, L3, 0x7000 | PAGE_VALID | PTE_NG);
    // ASID switch alone must not flush the TLB and must miss the old tag.
    assert_eq!(
        mmu.translate_state(&asid2, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x7123
    );
    // ASID 1 still sees its cached translation.
    assert_eq!(
        mmu.translate_state(&asid1, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x6123
    );
    mmu.invalidate(&asid1, TlbInvalidation::Asid(1));
    assert_eq!(
        mmu.translate_state(&asid1, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x7123
    );

    // VA invalidation.
    write_u64(&bus, L3, 0x6000 | PAGE_VALID | PTE_NG);
    assert_eq!(
        mmu.translate_state(&asid1, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x7123
    );
    mmu.invalidate(
        &asid1,
        TlbInvalidation::Va {
            va: VA & !0xFFF,
            asid: 1,
            all_asids: false,
            last_level: false,
        },
    );
    assert_eq!(
        mmu.translate_state(&asid1, ExceptionLevel::El1, VA, AccessType::Load)
            .unwrap(),
        0x6123
    );
}

#[test]
fn stage1_permission_ap_uxn_pxn_faults() {
    let leaf = 0x6000 | PAGE_VALID;
    assert_eq!(
        translate_leaf(leaf, AccessType::Store, ExceptionLevel::El1).unwrap(),
        0x6123
    );

    let ro = leaf | PTE_AP_RO;
    let fault = translate_leaf(ro, AccessType::Store, ExceptionLevel::El1).unwrap_err();
    assert_eq!((fault.fsc, fault.level, fault.va), (0x0F, 3, VA));
    assert_eq!(
        translate_leaf(ro, AccessType::Load, ExceptionLevel::El1).unwrap(),
        0x6123
    );

    let fault = translate_leaf(leaf, AccessType::Load, ExceptionLevel::El0).unwrap_err();
    assert_eq!((fault.fsc, fault.level), (0x0F, 3));
    let user = leaf | PTE_AP_EL0;
    assert_eq!(
        translate_leaf(user, AccessType::Load, ExceptionLevel::El0).unwrap(),
        0x6123
    );
    assert_eq!(
        translate_leaf(user, AccessType::Store, ExceptionLevel::El0).unwrap(),
        0x6123
    );
    let fault =
        translate_leaf(user | PTE_AP_RO, AccessType::Store, ExceptionLevel::El0).unwrap_err();
    assert_eq!(fault.fsc, 0x0F);

    let uxn = leaf | PTE_UXN;
    let fault = translate_leaf(uxn, AccessType::Fetch, ExceptionLevel::El0).unwrap_err();
    assert_eq!(fault.fsc, 0x0F);
    assert_eq!(
        translate_leaf(uxn, AccessType::Fetch, ExceptionLevel::El1).unwrap(),
        0x6123
    );

    let pxn = leaf | PTE_PXN;
    let fault = translate_leaf(pxn, AccessType::Fetch, ExceptionLevel::El1).unwrap_err();
    assert_eq!(fault.fsc, 0x0F);
    assert_eq!(
        translate_leaf(pxn, AccessType::Fetch, ExceptionLevel::El0).unwrap(),
        0x6123
    );
}

#[test]
fn stage1_access_flag_and_translation_faults() {
    let no_af = 0x6000 | 0b11;
    let fault = translate_leaf(no_af, AccessType::Load, ExceptionLevel::El1).unwrap_err();
    assert_eq!((fault.fsc, fault.level), (0x0B, 3));

    // TCR_EL1.HA enables hardware access-flag update.
    let (result, bus) =
        translate_leaf_tcr(no_af, AccessType::Load, ExceptionLevel::El1, 16 | TCR_HA);
    assert_eq!(result.unwrap(), 0x6123);
    assert_eq!(read_u64(&bus, L3) & (1 << 10), 1 << 10);

    let fault = translate_leaf(0, AccessType::Load, ExceptionLevel::El1).unwrap_err();
    assert_eq!((fault.fsc, fault.level), (0x07, 3));

    // Non-canonical VA for T0SZ=16 (48-bit VA range).
    let bus = make_bus(0x10000);
    build_4k_tables(&bus, 0x6000 | PAGE_VALID);
    let mmu = ArmMmu::new(bus);
    let enabled = regs(1, 16, L0);
    let fault = mmu
        .translate_state(
            &enabled,
            ExceptionLevel::El1,
            0x0001_0000_0000_0000,
            AccessType::Load,
        )
        .unwrap_err();
    assert_eq!(fault.fsc, 0x00);
}

#[test]
fn stage1_2mb_block_mapping() {
    let bus = make_bus(0x10000);
    write_u64(&bus, L0, L1 | 0b11);
    write_u64(&bus, L1, L2 | 0b11);
    // VPN2 for VA 0x0020_0000 is 1; map PA 0x0080_0000 as a 2 MiB block.
    write_u64(&bus, L2 + 8, 0x0080_0000 | 1 | (1 << 10));
    let mmu = ArmMmu::new(bus);
    let enabled = regs(1, 16, L0);
    let va = 0x0020_1234;
    assert_eq!(
        mmu.translate_state(&enabled, ExceptionLevel::El1, va, AccessType::Load)
            .unwrap(),
        0x0080_1234
    );
}

fn movz(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xD280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn mrs(rt: u32, sysreg: u16) -> u32 {
    0xD520_0000 | (u32::from(sysreg) << 5) | rt
}

fn movk(rd: u32, imm16: u32, shift: u32) -> u32 {
    0xF280_0000 | ((shift / 16) << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn msr(sysreg: u16, rt: u32) -> u32 {
    0xD500_0000 | (u32::from(sysreg) << 5) | rt
}

#[test]
fn cpu_enables_stage1_mmu_and_tlbi_vae1_refreshes_translation() {
    const BASE: u64 = 0x4000_0000;
    const SIZE: usize = 0x20000;
    let dram = Arc::new(Dram::with_base("dram", SIZE, BASE));
    let mut bus = MemBus::new("sys-bus");
    bus.map(dram as Arc<dyn MemTarget>, BASE, MemAttrs::rw(), None)
        .unwrap();
    let bus = Arc::new(bus);

    let l1 = BASE + 0x2000;
    let l2 = BASE + 0x3000;
    let l3 = BASE + 0x4000;
    let page_a = BASE + 0x5000;
    let page_b = BASE + 0x6000;
    // Current code (VA 0x4000_0000+) is identity mapped by a 1 GiB block.
    let identity_block = (BASE & 0x0000_FFFF_C000_0000) | 1 | (1 << 10);
    write_u64(&bus, l1 + 8, identity_block);
    write_u64(&bus, l1, l2 | 0b11);
    write_u64(&bus, l2 + 2 * 8, l3 | 0b11);
    write_u64(&bus, l3, page_a | PAGE_VALID);
    write_u64(&bus, page_a, 0x1122_3344_5566_7788);
    write_u64(&bus, page_b, 0xAABB_CCDD_EEFF_0011);

    let mut cpu = ArmCpu::with_bus("mmu-cpu", bus.clone(), BASE);
    cpu.set_jit_enabled(false);
    let prog = [
        movz(0, 0x8000, 0),
        movk(0, 0x4000, 16), // VBAR = BASE + 0x8000
        msr(SYSREG_VBAR_EL1, 0),
        movz(0, 0x2000, 0),
        movk(0, 0x4000, 16), // X0 = TTBR0 = BASE + 0x2000
        msr(SYSREG_TTBR0_EL1, 0),
        movz(0, 25, 0), // T0SZ=25 -> 39-bit VA, start level 1
        msr(SYSREG_TCR_EL1, 0),
        movz(0, 1, 0),
        msr(SYSREG_SCTLR_EL1, 0), // enable MMU
        movz(1, 0x40, 16),        // X1 = VA 0x400000
        movz(3, 0x400, 0),        // X3 = VA >> 12 for TLBI
        0xF940_0022,              // LDR X2, [X1]
        0xD508_8723,              // TLBI VAE1, X3
        0xF940_0024,              // LDR X4, [X1]
        movz(5, 0x60, 16),        // X5 = unmapped VA 0x600000
        0xF940_00A6,              // LDR X6, [X5] -> data abort
        0x1400_0000,              // B .
    ];
    let bytes: Vec<u8> = prog.iter().flat_map(|w| w.to_le_bytes()).collect();
    cpu.load_binary(&bytes, 0);
    // Sync exception handler at VBAR + 0x200.
    let handler = [
        mrs(10, SYSREG_ESR_EL1),
        mrs(11, SYSREG_FAR_EL1),
        mrs(12, SYSREG_ELR_EL1),
        movz(13, 0x77, 0),
        0x1400_0000,
    ];
    let handler_bytes: Vec<u8> = handler.iter().flat_map(|w| w.to_le_bytes()).collect();
    cpu.load_binary(&handler_bytes, 0x8200);
    cpu.set_pc(BASE);

    for _ in 0..13 {
        cpu.exec(1).unwrap();
    }
    assert_eq!(cpu.reg(2), 0x1122_3344_5566_7788);
    assert_eq!(cpu.pc(), BASE + 52);

    // Remap the page to page_b; the TLB still holds page_a until TLBI VAE1.
    write_u64(&bus, l3, page_b | PAGE_VALID);
    cpu.exec(1).unwrap(); // TLBI VAE1, X3
    assert_eq!(cpu.pc(), BASE + 56);
    cpu.exec(1).unwrap(); // LDR X4, [X1]
    assert_eq!(cpu.reg(4), 0xAABB_CCDD_EEFF_0011);
    assert_eq!(cpu.pc(), BASE + 60);

    // Load from an unmapped L2 entry: data abort to EL1 sync vector +0x200.
    cpu.exec(1).unwrap(); // MOVZ X5, #0x60, LSL #16
    cpu.exec(1).unwrap(); // LDR X6, [X5] -> fault
    assert_eq!(cpu.pc(), BASE + 0x8200);
    for _ in 0..4 {
        cpu.exec(1).unwrap();
    }
    assert_eq!(cpu.reg(13), 0x77);
    let esr = cpu.reg(10);
    assert_eq!((esr >> 26) & 0x3F, 0x25, "EC = data abort from current EL");
    assert_eq!(esr & 0x3F, 0x06, "translation fault at level 2");
    assert_eq!((esr >> 6) & 1, 0, "WnR = read");
    assert_eq!(cpu.reg(11), 0x0060_0000, "FAR_EL1");
    assert_eq!(cpu.reg(12), BASE + 64, "ELR_EL1 points at faulting LDR");
}
