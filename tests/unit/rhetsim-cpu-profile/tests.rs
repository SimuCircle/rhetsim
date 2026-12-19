use rhetsim_cpu_profile::*;

#[test]
fn lookup_returns_generic_riscv_descriptor() {
    let profile = lookup(CpuArch::Riscv, "c908-full").expect("riscv profile");
    assert_eq!(profile.arch, CpuArch::Riscv);
    assert_eq!(profile.name, "thead-c908-full");
    assert_eq!(profile.vendor, "T-Head");
    assert!(profile.dts_isa.starts_with("rv64imafdc_"));
    assert_eq!(profile, RiscvCpuType::THeadC908Full.profile().desc());
    assert!(profile.ensure_implemented().is_ok());
}

#[test]
fn lookup_unknown_profile_is_an_error() {
    let error = lookup(CpuArch::Riscv, "not-a-cpu").expect_err("unknown profile");
    assert!(error.contains("unknown RISC-V CPU type"), "{error}");
}

#[test]
fn reserved_architectures_report_no_profiles() {
    for arch in [CpuArch::Arm, CpuArch::Aarch64] {
        let error = lookup(arch, "cortex-a53").expect_err("reserved");
        assert!(error.contains("no "), "{error}");
        assert!(!arch.has_profiles());
    }
    assert!(lookup(CpuArch::X86, "host").is_err());
    assert_eq!(CpuArch::Riscv.profile_key(), Some("cpu_type"));
    assert_eq!(CpuArch::Aarch64.profile_key(), Some("cpu"));
    assert_eq!(CpuArch::X86.profile_key(), None);
}

#[test]
fn unit_kinds_map_to_architectures() {
    assert_eq!(
        CpuArch::from_unit_kind("rhetsim-cpu-riscv"),
        Some(CpuArch::Riscv)
    );
    assert_eq!(
        CpuArch::from_unit_kind("rhetsim-cpu-arm"),
        Some(CpuArch::Arm)
    );
    assert_eq!(
        CpuArch::from_unit_kind("rhetsim-cpu-aarch64"),
        Some(CpuArch::Aarch64)
    );
    assert_eq!(
        CpuArch::from_unit_kind("rhetsim-cpu-x86"),
        Some(CpuArch::X86)
    );
    assert_eq!(CpuArch::from_unit_kind("rhetsim-io-uart"), None);
    assert_eq!(CpuArch::parse("rv64").unwrap(), CpuArch::Riscv);
    assert_eq!(CpuArch::parse("aarch64").unwrap(), CpuArch::Aarch64);
    assert!(CpuArch::parse("mips").is_err());
}
