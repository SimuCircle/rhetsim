use rhetsim_cpu_riscv::csr::*;
use rhetsim_cpu_riscv::profile::RiscvCpuType;

#[test]
fn test_misa() {
    let csr = CsrFile::new(0);
    let misa = csr.read(MISA, 0).unwrap();
    assert_eq!(misa >> 62, 2);
    assert!(misa & (1 << 8) != 0); // I
    assert!(misa & (1 << 12) != 0); // M
    assert!(misa & (1 << 0) != 0); // A
    assert!(misa & (1 << 2) != 0); // C
    assert!(misa & (1 << 18) != 0); // S
    assert!(misa & (1 << 20) != 0); // U
}

#[test]
fn test_misa_without_compressed() {
    let csr = CsrFile::new_with_type(0, RiscvCpuType::RhetSimRv64Ima);
    let misa = csr.read(MISA, 0).unwrap();
    assert_eq!(misa & (1 << 2), 0); // C
}

#[test]
fn test_fcsr_views() {
    let mut csr = CsrFile::new(0);
    csr.write(FCSR, 0x5A);
    assert_eq!(csr.read(FCSR, 0), Some(0x5A));
    assert_eq!(csr.read(FFLAGS, 0), Some(0x1A));
    assert_eq!(csr.read(FRM, 0), Some(2));

    csr.write(FFLAGS, 0x05);
    assert_eq!(csr.read(FCSR, 0), Some(0x45));
    csr.write(FRM, 0x03);
    assert_eq!(csr.read(FCSR, 0), Some(0x65));
}

#[test]
fn test_sscofpmf_counters() {
    let mut csr = CsrFile::new(0);
    csr.advance_counters(5);
    assert_eq!(csr.read(MCYCLE, 0), Some(5));
    assert_eq!(csr.read(MINSTRET, 0), Some(5));
    assert_eq!(csr.read(MHPMCOUNTER3, 0), Some(5));

    csr.write(MCOUNTINHIBIT, 1);
    csr.advance_counters(1);
    assert_eq!(csr.read(MCYCLE, 0), Some(5));
    assert_eq!(csr.read(MINSTRET, 0), Some(6));

    csr.write(MCOUNTINHIBIT, 0);
    csr.mhpmcounter[3] = u64::MAX;
    csr.advance_counters(1);
    assert_ne!(csr.mhpmevent[3] & (1 << 63), 0);
    assert_ne!(csr.mip & MIP_LCOFI, 0);
    assert_ne!(csr.read(SCOUNTOVF, 0).unwrap() & (1 << 3), 0);
}

#[test]
fn test_pending_interrupt() {
    let mut csr = CsrFile::new(0);
    assert!(csr.pending_interrupt(PRV_M).is_none());

    csr.mip = MIP_MTIP;
    csr.mie = MIP_MTIP;
    assert!(csr.pending_interrupt(PRV_M).is_none());

    csr.mstatus = MSTATUS_MIE;
    assert_eq!(csr.pending_interrupt(PRV_M), Some(7));

    csr.mip |= MIP_MEIP;
    csr.mie |= MIP_MEIP;
    assert_eq!(csr.pending_interrupt(PRV_M), Some(11));
}

#[test]
fn test_delegated_interrupt() {
    let mut csr = CsrFile::new(0);
    csr.mip = MIP_STIP;
    csr.mie = MIP_STIP;
    csr.mideleg = MIP_STIP;
    csr.mstatus = MSTATUS_SIE;

    assert_eq!(csr.pending_interrupt(PRV_S), Some(5));
    assert!(csr.pending_interrupt(PRV_M).is_none());
}

#[test]
fn test_sstatus_view() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE | MSTATUS_SIE | MSTATUS_SPP;

    let sstatus = csr.read(SSTATUS, 0).unwrap();
    assert!(sstatus & MSTATUS_SIE != 0);
    assert!(sstatus & MSTATUS_SPP != 0);
    assert!(sstatus & MSTATUS_MIE == 0); // MIE not visible through sstatus
}

#[test]
fn test_sie_sip_view() {
    let mut csr = CsrFile::new(0);
    csr.mideleg = MIP_STIP | MIP_SEIP;
    csr.mie = MIP_MTIP | MIP_STIP | MIP_SEIP | MIP_SSIP;
    assert_eq!(csr.read(SIE, 0).unwrap(), MIP_STIP | MIP_SEIP);

    csr.mip = MIP_MSIP | MIP_SSIP | MIP_STIP | MIP_SEIP;
    assert_eq!(csr.read(SIP, 0).unwrap(), MIP_STIP | MIP_SEIP);
}

#[test]
fn sie_sip_writes_are_gated_by_mideleg() {
    let mut csr = CsrFile::new(0);
    csr.mideleg = MIP_SSIP | MIP_STIP;
    csr.mie = MIP_MTIP | MIP_SEIP;
    csr.write(SIE, MIP_SSIP | MIP_STIP | MIP_SEIP);
    // Only delegated bits are writable through SIE; non-delegated mie bits
    // keep their previous value.
    assert_eq!(csr.mie, MIP_MTIP | MIP_SSIP | MIP_STIP | MIP_SEIP);
    csr.write(SIE, 0);
    assert_eq!(csr.mie, MIP_MTIP | MIP_SEIP);

    // SIP.SSIP is writable only when SSIP is delegated.
    let mut csr = CsrFile::new(0);
    csr.write(SIP, MIP_SSIP);
    assert_eq!(csr.mip & MIP_SSIP, 0);
    csr.mideleg = MIP_STIP;
    csr.write(SIP, MIP_SSIP);
    assert_eq!(csr.mip & MIP_SSIP, 0);
    csr.mideleg = MIP_SSIP;
    csr.write(SIP, MIP_SSIP);
    assert_eq!(csr.mip & MIP_SSIP, MIP_SSIP);
    csr.write(SIP, 0);
    assert_eq!(csr.mip & MIP_SSIP, 0);
}

#[test]
fn test_trap_enter_mret() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE;
    csr.mtvec = 0x8000_1000;

    let target = csr.trap_enter_m(0x8000_0100, MCAUSE_INTERRUPT | 7, 0, PRV_M);
    assert_eq!(target, 0x8000_1000);
    assert_eq!(csr.mepc, 0x8000_0100);
    assert_eq!(csr.mcause, MCAUSE_INTERRUPT | 7);
    assert!(csr.mstatus & MSTATUS_MIE == 0);
    assert!(csr.mstatus & MSTATUS_MPIE != 0);
    assert_eq!((csr.mstatus & MSTATUS_MPP_MASK) >> 11, PRV_M as u64);

    let (ret_pc, ret_mode) = csr.mret();
    assert_eq!(ret_pc, 0x8000_0100);
    assert_eq!(ret_mode, PRV_M);
    assert!(csr.mstatus & MSTATUS_MIE != 0);
}

#[test]
fn test_trap_enter_sret() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_SIE;
    csr.stvec = 0x8000_2000;

    let target = csr.trap_enter_s(0x8000_0200, 13, 0xDEAD, PRV_S);
    assert_eq!(target, 0x8000_2000);
    assert_eq!(csr.sepc, 0x8000_0200);
    assert_eq!(csr.scause, 13);
    assert_eq!(csr.stval, 0xDEAD);
    assert!(csr.mstatus & MSTATUS_SIE == 0);
    assert!(csr.mstatus & MSTATUS_SPIE != 0);
    assert!(csr.mstatus & MSTATUS_SPP != 0);

    let (ret_pc, ret_mode) = csr.sret();
    assert_eq!(ret_pc, 0x8000_0200);
    assert_eq!(ret_mode, PRV_S);
    assert!(csr.mstatus & MSTATUS_SIE != 0);
}

#[test]
fn test_vectored_mtvec() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE;
    csr.mtvec = 0x8000_1001;

    let target = csr.trap_enter_m(0x8000_0100, MCAUSE_INTERRUPT | 7, 0, PRV_M);
    assert_eq!(target, 0x8000_1000 + 7 * 4);
}

#[test]
fn test_delegation() {
    let mut csr = CsrFile::new(0);
    csr.medeleg = (1 << 13) | (1 << 15);
    assert!(csr.is_delegated(13));
    assert!(csr.is_delegated(15));
    assert!(!csr.is_delegated(11));

    csr.mideleg = MIP_STIP;
    assert!(csr.is_delegated(MCAUSE_INTERRUPT | 5));
    assert!(!csr.is_delegated(MCAUSE_INTERRUPT | 7));
}

#[test]
fn test_mret_to_s_mode() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE | MSTATUS_MPIE | (PRV_S as u64) << 11;
    csr.mepc = 0x8000_2000;

    let (pc, mode) = csr.mret();
    assert_eq!(pc, 0x8000_2000);
    assert_eq!(mode, PRV_S);
}

#[test]
fn test_stimecmp() {
    let mut csr = CsrFile::new(0);
    assert_eq!(csr.read(STIMECMP, 0).unwrap(), u64::MAX);
    assert!(!csr.sstc_active);

    csr.write(STIMECMP, 12345);
    assert_eq!(csr.read(STIMECMP, 0).unwrap(), 12345);
    assert!(csr.sstc_active);

    csr.reset();
    assert_eq!(csr.read(STIMECMP, 0).unwrap(), u64::MAX);
    assert!(!csr.sstc_active);
}

#[test]
fn test_mip_software_injection_bits_writable() {
    let mut csr = CsrFile::new(0);
    csr.write(MIP, MIP_SSIP | MIP_STIP | MIP_SEIP | MIP_MSIP);
    assert_eq!(
        csr.mip & (MIP_SSIP | MIP_STIP | MIP_SEIP | MIP_MSIP),
        MIP_SSIP | MIP_STIP | MIP_SEIP | MIP_MSIP
    );
    // Hardware-driven bits stay read-only.
    csr.write(MIP, MIP_MTIP | MIP_MEIP);
    assert_eq!(csr.mip & (MIP_MTIP | MIP_MEIP), 0);
}

#[test]
fn test_save_load() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE;
    csr.mtvec = 0x1234;
    csr.mepc = 0x5678;
    csr.stvec = 0x9ABC;
    csr.satp = 0xDEF0;
    csr.stimecmp = 0x1234_5678_9ABC_DEF0;
    csr.sstc_active = true;
    let data = csr.save();

    let mut csr2 = CsrFile::new(0);
    csr2.load(&data);
    assert_eq!(csr2.mstatus, MSTATUS_MIE);
    assert_eq!(csr2.mtvec, 0x1234);
    assert_eq!(csr2.mepc, 0x5678);
    assert_eq!(csr2.stvec, 0x9ABC);
    assert_eq!(csr2.satp, 0xDEF0);
    assert_eq!(csr2.stimecmp, 0x1234_5678_9ABC_DEF0);
    assert!(csr2.sstc_active);
}

#[test]
fn test_load_pre_sstc_snapshot() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE;
    csr.stvec = 0x9ABC;
    csr.satp = 0xDEF0;
    csr.stimecmp = 42;
    csr.sstc_active = true;

    let data = csr.save();
    let legacy = &data[..17 * 8];

    let mut csr2 = CsrFile::new(0);
    csr2.load(legacy);
    assert_eq!(csr2.mstatus, MSTATUS_MIE);
    assert_eq!(csr2.stvec, 0x9ABC);
    assert_eq!(csr2.satp, 0xDEF0);
    assert_eq!(csr2.stimecmp, u64::MAX);
    assert!(!csr2.sstc_active);
    assert_eq!(csr2.fcsr, 0);
}

#[test]
fn test_load_19_field_snapshot_preserves_timer_and_defaults_fcsr() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE;
    csr.stimecmp = 0x1234_5678_9ABC_DEF0;
    csr.sstc_active = true;
    csr.fcsr = 0x80;

    let data = csr.save();
    let legacy = &data[..19 * 8];

    let mut csr2 = CsrFile::new(0);
    csr2.fcsr = 0x55;
    csr2.load(legacy);
    assert_eq!(csr2.mstatus, MSTATUS_MIE);
    assert_eq!(csr2.stimecmp, 0x1234_5678_9ABC_DEF0);
    assert!(csr2.sstc_active);
    assert_eq!(csr2.fcsr, 0);

    let mut csr3 = CsrFile::new(0);
    csr3.load(&data);
    assert_eq!(csr3.stimecmp, 0x1234_5678_9ABC_DEF0);
    assert!(csr3.sstc_active);
    assert_eq!(csr3.fcsr, 0x80);
}

#[test]
fn test_vector_vxsat_vxrm_aliases() {
    let mut csr = CsrFile::new(0);
    csr.write(VXRM, 2);
    assert_eq!(csr.read(VXRM, 0), Some(2));
    csr.write(VXSAT, 1);
    assert_eq!(csr.read(VXSAT, 0), Some(1));
    assert_eq!(csr.read(VCSR, 0), Some(0b101));
    csr.write(VCSR, 0b110);
    assert_eq!(csr.read(VXRM, 0), Some(3));
    assert_eq!(csr.read(VXSAT, 0), Some(0));
}

#[test]
fn unmapped_csrs_are_not_implemented() {
    let csr = CsrFile::new(0);
    assert_eq!(csr.read(0x7C0, 0), None);
    assert_eq!(csr.read(0x800, 0), None);
    assert_eq!(csr.read(0xDB0, 0), None); // mtopi
}

#[test]
fn misa_is_warl_with_fixed_mxl() {
    let mut csr = CsrFile::new_with_type(0, RiscvCpuType::C908);
    let initial = csr.read(MISA, 0).unwrap();
    assert_eq!(initial >> 62, 2);
    assert_eq!(initial & (1 << 21), 0); // c908 has no V

    // Unknown extension bits and MXL writes are ignored.
    csr.write(MISA, u64::MAX);
    let after_all = csr.read(MISA, 0).unwrap();
    assert_eq!(after_all >> 62, 2);
    assert_eq!(after_all, initial);

    // Clearing an implemented extension bit takes effect.
    csr.write(MISA, initial & !(1 << 2));
    let after_clear = csr.read(MISA, 0).unwrap();
    assert_eq!(after_clear & (1 << 2), 0);
    assert!(!csr.has_compressed());
    assert_eq!(after_clear >> 62, 2);

    // A vector bit cannot be enabled on a non-V profile.
    csr.write(MISA, after_all | (1 << 21));
    assert_eq!(csr.read(MISA, 0).unwrap() & (1 << 21), 0);

    // Clearing F clears mstatus.FS.
    csr.write(MSTATUS, MSTATUS_FS_DIRTY);
    csr.write(MISA, initial & !(1 << 5));
    assert_eq!(csr.read(MSTATUS, 0).unwrap() & MSTATUS_FS_MASK, 0);
}

#[test]
fn counter_enable_checks_mcounteren_and_scounteren() {
    let mut csr = CsrFile::new(0);
    assert!(!csr.counter_access_allowed(CYCLE, PRV_S));
    assert!(!csr.counter_access_allowed(TIME, PRV_S));
    csr.write(MCOUNTEREN, 0b001);
    assert!(csr.counter_access_allowed(CYCLE, PRV_S));
    assert!(!csr.counter_access_allowed(TIME, PRV_S));
    assert!(!csr.counter_access_allowed(CYCLE, PRV_U));
    csr.write(SCOUNTEREN, 0b001);
    assert!(csr.counter_access_allowed(CYCLE, PRV_U));
    assert!(csr.counter_access_allowed(CYCLE, PRV_M));
}

#[test]
fn mstatus_sd_is_derived_from_dirty_state() {
    let mut csr = CsrFile::new(0);
    csr.write(MSTATUS, MSTATUS_FS_INITIAL);
    assert_eq!(csr.read(MSTATUS, 0).unwrap() & (1 << 63), 0);
    assert_eq!(csr.read(SSTATUS, 0).unwrap() & (1 << 63), 0);

    csr.write(MSTATUS, MSTATUS_FS_DIRTY);
    assert_ne!(csr.read(MSTATUS, 0).unwrap() & (1 << 63), 0);
    assert_ne!(csr.read(SSTATUS, 0).unwrap() & (1 << 63), 0);

    // SD is read-only; clearing FS clears it and a direct SD write is ignored.
    csr.write(MSTATUS, MSTATUS_FS_INITIAL);
    assert_eq!(csr.read(MSTATUS, 0).unwrap() & (1 << 63), 0);
    csr.write(MSTATUS, 1 << 63);
    assert_eq!(csr.read(MSTATUS, 0).unwrap() & (1 << 63), 0);
}

#[test]
fn epc_tvec_and_medeleg_have_warl_masks() {
    let mut csr = CsrFile::new(0);
    // tvec keeps only the valid mode bit (bit 0); bit 1 is read-only zero.
    csr.write(MTVEC, 0x1003);
    assert_eq!(csr.read(MTVEC, 0), Some(0x1001));
    csr.write(STVEC, 0x2002);
    assert_eq!(csr.read(STVEC, 0), Some(0x2000));

    // With C enabled IALIGN=16, so misaligned-fetch (bit 0) is not delegatable.
    csr.write(MEDELEG, 0xFFFF_FFFF);
    let deleg = csr.read(MEDELEG, 0).unwrap();
    assert_eq!(deleg & 1, 0);
    assert_ne!(deleg & (1 << 9), 0);
    assert_eq!(deleg & (1 << 14), 0);

    // EPC bit 1 is visible while C is enabled, and masked when C is cleared.
    csr.write(MEPC, 0x1002);
    assert_eq!(csr.read(MEPC, 0), Some(0x1002));
    let misa = csr.read(MISA, 0).unwrap();
    csr.write(MISA, misa & !(1 << 2));
    assert_eq!(csr.read(MEPC, 0), Some(0x1000));
    csr.write(SEPC, 0x2002);
    assert_eq!(csr.read(SEPC, 0), Some(0x2000));

    // IALIGN=32 allows delegating instruction-address-misaligned exceptions.
    let deleg = csr.read(MEDELEG, 0).unwrap();
    csr.write(MEDELEG, deleg | 1);
    assert_eq!(csr.read(MEDELEG, 0).unwrap() & 1, 1);
}

#[test]
fn mideleg_is_warl_and_machine_interrupts_cannot_be_delegated() {
    let mut csr = CsrFile::new(0);
    csr.write(MIDELEG, u64::MAX);
    let allowed = MIP_SSIP | MIP_STIP | MIP_SEIP | MIP_LCOFI;
    assert_eq!(csr.mideleg & allowed, allowed);
    assert_eq!(csr.mideleg & !allowed, 0);
    assert!(!csr.is_delegated(MCAUSE_INTERRUPT | 7));

    // Even if a snapshot/field corruption contains MTIP in mideleg, the
    // hardware-generated interrupt remains an M-level interrupt.
    csr.mideleg |= MIP_MTIP;
    csr.mip = MIP_MTIP;
    csr.mie = MIP_MTIP;
    csr.mstatus = MSTATUS_MIE;
    assert_eq!(csr.pending_interrupt(PRV_M), Some(7));
    // From S-mode an undelegated M-level interrupt is still delivered to M.
    assert_eq!(csr.pending_interrupt(PRV_S), Some(7));
}

#[test]
fn mstatus_mpp_is_warl_and_mprv_clears_on_lower_returns() {
    let mut csr = CsrFile::new(0);
    // Reset MPP is U; writing reserved mode 2 preserves U.
    csr.write(MSTATUS, (2 << 11) | MSTATUS_SIE);
    assert_eq!(csr.mstatus & MSTATUS_MPP_MASK, 0);
    assert_ne!(csr.mstatus & MSTATUS_SIE, 0);

    // With MPP=S, writing 2 preserves S while updating other fields.
    csr.write(MSTATUS, 1 << 11);
    csr.write(MSTATUS, (2 << 11) | MSTATUS_SUM);
    assert_eq!(csr.mstatus & MSTATUS_MPP_MASK, 1 << 11);
    assert_ne!(csr.mstatus & MSTATUS_SUM, 0);

    // Trap entry into M-mode updates MPP/MPIE/MIE but does not clear MPRV
    // (the privileged spec only clears it on MRET/SRET to a lower mode).
    csr.mstatus |= MSTATUS_MPRV | MSTATUS_MIE;
    let _ = csr.trap_enter_m(0x1000, 2, 0, PRV_U);
    assert_ne!(csr.mstatus & MSTATUS_MPRV, 0);
    assert_eq!(csr.mstatus & MSTATUS_MPP_MASK, 0);

    // MRET to S/U clears MPRV; MRET to M preserves it.
    csr.mstatus = MSTATUS_MPRV | MSTATUS_MPIE | (PRV_S as u64) << 11;
    let (_, mode) = csr.mret();
    assert_eq!(mode, PRV_S);
    assert_eq!(csr.mstatus & MSTATUS_MPRV, 0);
    csr.mstatus = MSTATUS_MPRV | MSTATUS_MPIE | (PRV_M as u64) << 11;
    let (_, mode) = csr.mret();
    assert_eq!(mode, PRV_M);
    assert_ne!(csr.mstatus & MSTATUS_MPRV, 0);

    // SRET also clears MPRV when leaving M-mode.
    csr.mstatus = MSTATUS_MPRV | MSTATUS_SPIE | MSTATUS_SPP;
    let (_, mode) = csr.sret();
    assert_eq!(mode, PRV_S);
    assert_eq!(csr.mstatus & MSTATUS_MPRV, 0);

    // Reserved MPP=2 in a loaded snapshot is sanitized and MRET returns U.
    let mut bad = CsrFile::new(0);
    let data = bad.save();
    let mut corrupt = data.clone();
    let mut mstatus = 0u64.to_le_bytes();
    mstatus.copy_from_slice(&corrupt[0..8]);
    let value = u64::from_le_bytes(mstatus) | (2u64 << 11);
    corrupt[0..8].copy_from_slice(&value.to_le_bytes());
    bad.load(&corrupt);
    assert_eq!(bad.mstatus & MSTATUS_MPP_MASK, 0);
    let (_, mode) = bad.mret();
    assert_eq!(mode, PRV_U);
}

#[test]
fn snapshot_preserves_misa_and_counter_enables() {
    let mut csr = CsrFile::new_with_type(0, RiscvCpuType::Virt);
    let initial = csr.read(MISA, 0).unwrap();
    csr.write(MISA, initial & !(1 << 12)); // clear M
    csr.write(MCOUNTEREN, 0x5);
    csr.write(SCOUNTEREN, 0x3);
    let data = csr.save();
    assert_eq!(data.len(), CsrFile::state_size());
    assert_eq!(CsrFile::state_size(), 110 * 8);

    let mut restored = CsrFile::new_with_type(0, RiscvCpuType::Virt);
    restored.load(&data);
    assert_eq!(restored.read(MISA, 0).unwrap(), initial & !(1 << 12));
    assert!(!restored.has_m());
    assert_eq!(restored.mcounteren, 0x5);
    assert_eq!(restored.scounteren, 0x3);

    // Old 106-field snapshots keep the profile's default misa and zero
    // counter enables.
    let mut legacy = CsrFile::new_with_type(0, RiscvCpuType::Virt);
    legacy.load(&data[..106 * 8]);
    assert_eq!(legacy.read(MISA, 0).unwrap(), initial);
    assert_eq!(legacy.mcounteren, 0);
    assert_eq!(legacy.scounteren, 0);
}

#[test]
fn vectored_trap_target_wraps_without_overflow() {
    let mut csr = CsrFile::new(0);
    csr.mstatus = MSTATUS_MIE;
    csr.mtvec = !0x3u64 | 1;
    let target = csr.trap_enter_m(0, MCAUSE_INTERRUPT | 7, 0, PRV_M);
    assert_eq!(target, (!0x3u64).wrapping_add(7 * 4));

    csr.stvec = (!0x3u64) | 1;
    let target = csr.trap_enter_s(0, MCAUSE_INTERRUPT | 5, 0, PRV_S);
    assert_eq!(target, (!0x3u64).wrapping_add(5 * 4));
}

#[test]
fn menvcfg_only_exposes_stce_and_survives_snapshot() {
    let mut csr = CsrFile::new(0);
    assert_eq!(csr.read(MENVCFG, 0), Some(0));
    csr.write(MENVCFG, u64::MAX);
    assert_eq!(csr.read(MENVCFG, 0), Some(MENVCFG_STCE));
    assert_eq!(csr.read(MENVCFGH, 0), Some(0x8000_0000));
    csr.write(MENVCFGH, 0);
    assert_eq!(csr.read(MENVCFG, 0), Some(MENVCFG_STCE));

    let data = csr.save();
    let mut restored = CsrFile::new(0);
    restored.load(&data);
    assert_eq!(restored.menvcfg, MENVCFG_STCE);

    // 109-field snapshots predate menvcfg and must clear residual state.
    let mut legacy = CsrFile::new(0);
    legacy.menvcfg = MENVCFG_STCE;
    legacy.load(&data[..109 * 8]);
    assert_eq!(legacy.menvcfg, 0);
}

#[test]
fn legacy_23_field_snapshot_reads_counters_without_mhp() {
    let mut csr = CsrFile::new(0);
    csr.mcycle = 0x11;
    csr.minstret = 0x22;
    csr.mcountinhibit = 0x5;
    csr.mhpmevent[3] = 0x33;
    csr.mhpmcounter[3] = 0x44;

    let data = csr.save();
    let mut restored = CsrFile::new(0);
    restored.mhpmevent = [0xAA; 32];
    restored.mhpmcounter = [0xBB; 32];
    restored.load(&data[..23 * 8]);
    assert_eq!(restored.mcycle, 0x11);
    assert_eq!(restored.minstret, 0x22);
    assert_eq!(restored.mcountinhibit, 0x5);
    assert_eq!(restored.mhpmevent, [0; 32]);
    assert_eq!(restored.mhpmcounter, [0; 32]);
}

#[test]
fn legacy_8_field_snapshot_clears_residual_csr_and_fp_state() {
    let mut source = CsrFile::new(0);
    source.mstatus = MSTATUS_MIE;
    source.mtvec = 0x1000;
    source.mepc = 0x2000;
    let data = source.save();

    let mut restored = CsrFile::new_with_type(7, RiscvCpuType::Virt);
    restored.medeleg = 0xFFFF;
    restored.mideleg = 0x222;
    restored.stvec = 0x3000;
    restored.satp = 0x8000_0000_0000_1000;
    restored.stimecmp = 0x40;
    restored.sstc_active = true;
    restored.fcsr = 0x1F;
    restored.mcycle = 0x55;
    restored.mhpmevent[3] = 0x66;
    restored.pmpcfg[0] = 0x1F;
    restored.pmpaddr[0] = 0x1234;
    restored.mseccfg = 1;
    restored.menvcfg = MENVCFG_STCE;
    restored.mcounteren = 0x7;
    restored.scounteren = 0x7;
    restored.vstart = 5;
    restored.vl = 6;
    restored.vtype = 7;
    restored.vcsr = 8;
    let initial_misa = restored.read(MISA, 0).unwrap();

    restored.load(&data[..8 * 8]);
    assert_eq!(restored.mstatus, MSTATUS_MIE);
    assert_eq!(restored.mtvec, 0x1000);
    assert_eq!(restored.mepc, 0x2000);
    assert_eq!(restored.mhartid, 7);
    assert_eq!(restored.read(MISA, 0), Some(initial_misa));
    assert_eq!(restored.medeleg, 0);
    assert_eq!(restored.mideleg, 0);
    assert_eq!(restored.stvec, 0);
    assert_eq!(restored.satp, 0);
    assert_eq!(restored.stimecmp, u64::MAX);
    assert!(!restored.sstc_active);
    assert_eq!(restored.fcsr, 0);
    assert_eq!(restored.mcycle, 0);
    assert_eq!(restored.minstret, 0);
    assert_eq!(restored.mcountinhibit, 0);
    assert_eq!(restored.mhpmevent, [0; 32]);
    assert_eq!(restored.mhpmcounter, [0; 32]);
    assert_eq!(restored.pmpcfg, [0; 2]);
    assert_eq!(restored.pmpaddr, [0; 16]);
    assert_eq!(restored.mseccfg, 0);
    assert_eq!(restored.menvcfg, 0);
    assert_eq!(restored.mcounteren, 0);
    assert_eq!(restored.scounteren, 0);
    assert_eq!(
        (restored.vstart, restored.vl, restored.vtype, restored.vcsr),
        (0, 0, 0, 0)
    );
}
