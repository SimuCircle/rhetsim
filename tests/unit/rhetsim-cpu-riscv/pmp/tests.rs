use rhetsim_cpu_riscv::csr::{CsrFile, PRV_M, PRV_S, PRV_U};
use rhetsim_cpu_riscv::mmu::AccessType;
use rhetsim_cpu_riscv::pmp::*;

fn csr_with_region(base: u64, size: u64, cfg: u8) -> CsrFile {
    let mut csr = CsrFile::new(0);
    csr.pmpaddr[0] = (base >> 2) | (size / 8 - 1);
    csr.pmpcfg[0] = cfg as u64;
    csr
}

#[test]
fn no_rules_deny_su_allow_m() {
    let csr = CsrFile::new(0);
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_U, 0x1000, 4, AccessType::Load));
}

#[test]
fn napot_region_permissions() {
    // 4 KiB at 0x1000, NAPOT, R/W, unlocked: applies to S/U only.
    let csr = csr_with_region(0x1000, 4096, 0x1B);
    assert!(check(&csr, PRV_S, 0x1000, 8, AccessType::Load));
    assert!(check(&csr, PRV_S, 0x1FF8, 8, AccessType::Store));
    assert!(!check(&csr, PRV_S, 0x1FFC, 8, AccessType::Load)); // partial
    assert!(!check(&csr, PRV_S, 0x2000, 8, AccessType::Load));
    assert!(check(&csr, PRV_M, 0x2000, 8, AccessType::Load));
    // Execute is not granted by R/W.
    assert!(!check(&csr, PRV_S, 0x1000, 2, AccessType::Fetch));
}

#[test]
fn access_enclosing_locked_rule_is_denied() {
    // 4-byte locked NA4 R-only rule at 0x1000. An 8-byte access spanning
    // 0x0FFC..0x1003 already fails, but a 16-byte access aligned so both
    // endpoints lie outside the rule (0x0FFC..0x100B) must fail too instead
    // of falling through to M-mode default permissions.
    let mut csr = CsrFile::new(0);
    csr.pmpaddr[0] = 0x1000 >> 2;
    csr.pmpcfg[0] = 0x91; // L | NA4 | R
    assert!(check(&csr, PRV_M, 0x0FFC, 4, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x0FFC, 8, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x0FFC, 16, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x0FFC, 16, AccessType::Store));
    // Fully inside and fully outside keep their normal decisions.
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Store));
    assert!(check(&csr, PRV_M, 0x2000, 4, AccessType::Load));
}

#[test]
fn locked_entry_restricts_m_mode() {
    // A locked R-only region at 0x2000 limits M-mode stores.
    let mut csr = CsrFile::new(0);
    csr.pmpaddr[1] = ((0x2000 >> 2) | (4096 / 8 - 1)) as u64;
    csr.pmpcfg[0] = 0x99u64 << 8; // entry 1: NAPOT | R | L
    assert!(check(&csr, PRV_M, 0x2000, 8, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x2000, 8, AccessType::Store));
    // L=0 entries do not apply to M-mode.
    let csr = csr_with_region(0x1000, 4096, 0x1B);
    assert!(check(&csr, PRV_M, 0x1000, 8, AccessType::Store));
    assert!(check(&csr, PRV_S, 0x1000, 8, AccessType::Store));
}

#[test]
fn mml_execute_only_region() {
    let mut csr = csr_with_region(0x1000, 4096, 0x18 | 0x80 | 0x04); // L|X
    csr.mseccfg = MSECCFG_MML;
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Fetch));
}

#[test]
fn mml_shared_region() {
    // L=1, R=0, W=1, X=1 shared RWX region.
    let mut csr = csr_with_region(0x1000, 4096, 0x18 | 0x80 | 0x02 | 0x04);
    csr.mseccfg = MSECCFG_MML;
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Store));
    assert!(check(&csr, PRV_S, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Store));
}

#[test]
fn mml_default_policy() {
    let mut csr = CsrFile::new(0);
    csr.mseccfg = MSECCFG_MML;
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Store));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));
}

#[test]
fn mmwp_default_denies_everything() {
    let mut csr = CsrFile::new(0);
    csr.mseccfg = MSECCFG_MMWP;
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));

    // A locked rule still grants access inside its range.
    let mut csr = csr_with_region(0x1000, 4096, 0x9F);
    csr.mseccfg = MSECCFG_MMWP;
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x2000, 4, AccessType::Load));
}

#[test]
fn locked_entries_resist_writes() {
    let mut csr = csr_with_region(0x1000, 4096, 0x9F);
    let old = csr.pmpcfg[0];
    assert!(!write_cfg(csr.mseccfg, &mut csr.pmpcfg, 0, 0x00));
    assert_eq!(csr.pmpcfg[0], old);
    assert!(!write_addr(
        csr.mseccfg,
        &csr.pmpcfg,
        &mut csr.pmpaddr,
        0,
        0
    ));
}

#[test]
fn rlb_bypasses_locked_entries() {
    let mut csr = CsrFile::new(0);
    assert!(write_mseccfg(&mut csr.mseccfg, &csr.pmpcfg, MSECCFG_RLB));
    assert!(write_cfg(csr.mseccfg, &mut csr.pmpcfg, 0, 0x9F));
    assert_eq!(cfg_byte(&csr.pmpcfg, 0), 0x9F);
    assert!(write_cfg(csr.mseccfg, &mut csr.pmpcfg, 0, 0x00));
    assert_eq!(cfg_byte(&csr.pmpcfg, 0), 0);
}

#[test]
fn mml_mmwp_are_sticky() {
    let mut csr = CsrFile::new(0);
    assert!(write_mseccfg(&mut csr.mseccfg, &csr.pmpcfg, MSECCFG_MML));
    assert!(!write_mseccfg(&mut csr.mseccfg, &csr.pmpcfg, 0));
    assert_eq!(csr.mseccfg & MSECCFG_MML, MSECCFG_MML);
    assert!(write_mseccfg(&mut csr.mseccfg, &csr.pmpcfg, MSECCFG_MMWP));
    assert!(!write_mseccfg(&mut csr.mseccfg, &csr.pmpcfg, 0));
    assert_eq!(
        csr.mseccfg & (MSECCFG_MML | MSECCFG_MMWP),
        MSECCFG_MML | MSECCFG_MMWP
    );
}

#[test]
fn rlb_cannot_be_enabled_after_locking() {
    let mut csr = csr_with_region(0x1000, 4096, 0x9F);
    assert!(!write_mseccfg(&mut csr.mseccfg, &csr.pmpcfg, MSECCFG_RLB));
    assert_eq!(csr.mseccfg & MSECCFG_RLB, 0);
}

#[test]
fn reserved_rw_encoding_ignored_without_mml() {
    let mut csr = CsrFile::new(0);
    // A=NAPOT, R=0, W=1 is reserved unless MML is set.
    assert!(!write_cfg(csr.mseccfg, &mut csr.pmpcfg, 0, 0x1A));
    assert_eq!(cfg_byte(&csr.pmpcfg, 0), 0);
    csr.mseccfg = MSECCFG_MML;
    assert!(write_cfg(csr.mseccfg, &mut csr.pmpcfg, 0, 0x1A));
    assert_eq!(cfg_byte(&csr.pmpcfg, 0), 0x1A);
}

#[test]
fn tor_zero_addr_is_an_empty_region() {
    let mut csr = CsrFile::new(0);
    // Entry 0: TOR | R/W, pmpaddr0 = 0, previous address = 0 -> empty.
    csr.pmpcfg[0] = 0x0B;
    csr.pmpaddr[0] = 0;
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_S, 0, 4, AccessType::Load));
    // M-mode still uses the unmatched default permissions.
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));

    // A non-empty TOR range [0, 0x1000) matches its first page only.
    let mut csr = CsrFile::new(0);
    csr.pmpcfg[0] = 0x0F; // TOR | R/W/X
    csr.pmpaddr[0] = 0x1000 >> 2;
    assert!(check(&csr, PRV_S, 0x0, 4, AccessType::Load));
    assert!(check(&csr, PRV_S, 0xFFC, 4, AccessType::Load));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));
}

fn smepmp_cfg(op: u8) -> u8 {
    let mut cfg = 0x18u8; // NAPOT
    if op & 8 != 0 {
        cfg |= PMP_L;
    }
    if op & 4 != 0 {
        cfg |= PMP_R;
    }
    if op & 2 != 0 {
        cfg |= PMP_W;
    }
    if op & 1 != 0 {
        cfg |= PMP_X;
    }
    cfg
}

#[test]
fn mml_rejects_executable_m_mode_only_and_locked_shared_rules() {
    for op in 0..16u8 {
        let mut pmpcfg = [0u64; 2];
        let mseccfg = MSECCFG_MML;
        let value = smepmp_cfg(op);
        let changed = write_cfg(mseccfg, &mut pmpcfg, 0, value);
        let invalid = matches!(op, 9 | 10 | 11 | 13);
        assert_eq!(changed, !invalid, "truth-table op {op:#06b}");
        if invalid {
            assert_eq!(cfg_byte(&pmpcfg, 0), 0);
        } else {
            assert_eq!(cfg_byte(&pmpcfg, 0), value);
        }
    }
}

#[test]
fn mml_rlb_allows_restricted_writes_and_locked_entries_need_rlb() {
    for op in [9u8, 10, 11, 13] {
        let mut pmpcfg = [0u64; 2];
        assert!(write_cfg(
            MSECCFG_MML | MSECCFG_RLB,
            &mut pmpcfg,
            0,
            smepmp_cfg(op)
        ));
        assert_eq!(cfg_byte(&pmpcfg, 0), smepmp_cfg(op));
    }

    let mut pmpcfg = [0u64; 2];
    let locked = smepmp_cfg(12); // L=1 R=1 W=0 X=0
    assert!(write_cfg(MSECCFG_MML, &mut pmpcfg, 0, locked));
    assert!(!write_cfg(MSECCFG_MML, &mut pmpcfg, 0, 0));
    assert_eq!(cfg_byte(&pmpcfg, 0), locked);
    assert!(write_cfg(MSECCFG_MML | MSECCFG_RLB, &mut pmpcfg, 0, 0));
    assert_eq!(cfg_byte(&pmpcfg, 0), 0);
}

#[test]
fn mml_shared_cases_10_and_15_follow_the_truth_table() {
    // Case 10 (L=1, R=0, W=1, X=0): shared code, execute-only in both modes.
    let mut csr = csr_with_region(0x1000, 4096, 0x9A);
    csr.mseccfg = MSECCFG_MML;
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(check(&csr, PRV_S, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Load));

    // Case 15 (L=1, R=1, W=1, X=1): shared read-only data in both modes.
    let mut csr = csr_with_region(0x1000, 4096, 0x9F);
    csr.mseccfg = MSECCFG_MML;
    assert!(check(&csr, PRV_M, 0x1000, 4, AccessType::Load));
    assert!(check(&csr, PRV_S, 0x1000, 4, AccessType::Load));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Store));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Store));
    assert!(!check(&csr, PRV_M, 0x1000, 4, AccessType::Fetch));
    assert!(!check(&csr, PRV_S, 0x1000, 4, AccessType::Fetch));
}
