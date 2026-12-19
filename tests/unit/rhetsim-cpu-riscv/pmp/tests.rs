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
