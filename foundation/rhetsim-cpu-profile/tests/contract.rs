//! Contract tests for the generic CPU profile registry.

use rhetsim_cpu_profile::{lookup, CpuArch, RiscvCpuType};

#[test]
fn riscv_profiles_are_consistent_with_generic_descriptors() {
    for cpu_type in RiscvCpuType::ALL {
        let profile = cpu_type.profile();
        let desc = lookup(CpuArch::Riscv, cpu_type.name())
            .unwrap_or_else(|error| panic!("{}: {error}", cpu_type.name()));
        assert_eq!(desc.arch, CpuArch::Riscv);
        assert_eq!(desc.name, profile.name);
        assert_eq!(desc.vendor, profile.vendor);
        assert_eq!(desc.dts_isa, profile.dts_isa);
        assert_eq!(desc.dts_compatible, profile.dts_compatible);
        assert_eq!(desc.mvendorid, profile.mvendorid);
        assert_eq!(desc.marchid, profile.marchid);
        assert_eq!(desc.mimpid, profile.mimpid);
        assert_eq!(desc, profile.desc());
        assert!(desc.ensure_implemented().is_ok());
        assert_eq!(profile.misa(), cpu_type.misa());
        assert!(profile.dts_isa.starts_with("rv64"));
    }
}

#[test]
fn generic_lookup_resolves_aliases_and_rejects_unknown_models() {
    let desc = lookup(CpuArch::Riscv, "u74").expect("u74 alias");
    assert_eq!(desc.name, "sifive-u74");
    assert_eq!(desc.arch, CpuArch::Riscv);
    assert!(lookup(CpuArch::Riscv, "not-a-profile").is_err());
    assert!(lookup(CpuArch::Aarch64, "cortex-a53").is_err());
}
