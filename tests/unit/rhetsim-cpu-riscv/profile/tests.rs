use rhetsim_cpu_riscv::profile::*;

#[test]
fn custom_profiles_are_complete() {
    assert!(RiscvCpuType::RhetSimRv64Ima.ensure_implemented().is_ok());
    assert!(RiscvCpuType::Virt.ensure_implemented().is_ok());
    assert!(RiscvCpuType::U74.ensure_implemented().is_ok());
    assert!(RiscvCpuType::C908.ensure_implemented().is_ok());
    assert!(RiscvCpuType::C908V.ensure_implemented().is_ok());
}

#[test]
fn virt_covers_all_standard_extensions() {
    let vendor = IsaExtensions::XTHEAD.union(IsaExtensions::XTHEAD_SYNC);
    let standard = U74_PROFILE
        .implemented
        .union(C908_PROFILE.implemented)
        .difference(vendor);
    let virt = RiscvCpuType::Virt.profile();
    assert_eq!(virt.implemented, standard);
    assert!(virt.implemented.contains(IsaExtensions::F));
    assert!(virt.implemented.contains(IsaExtensions::D));
    assert!(virt.implemented.contains(IsaExtensions::SMEPMP));
    assert!(!virt.implemented.contains(IsaExtensions::XTHEAD));
    assert!(!virt.implemented.contains(IsaExtensions::XTHEAD_SYNC));
    assert!(!virt.implemented.contains(IsaExtensions::V));
}

#[test]
fn ima_is_a_test_only_fixture() {
    assert!(!RiscvCpuType::ALL.contains(&RiscvCpuType::RhetSimRv64Ima));
    assert!(RiscvCpuType::parse("rv64ima").is_err());
}

#[test]
fn public_profiles_report_missing_features() {
    assert!(RiscvCpuType::U74.ensure_implemented().is_ok());
    assert!(RiscvCpuType::U74
        .profile()
        .implemented
        .contains(IsaExtensions::F));
    assert!(RiscvCpuType::U74
        .profile()
        .implemented
        .contains(IsaExtensions::D));

    assert!(RiscvCpuType::C908.ensure_implemented().is_ok());
    assert!(RiscvCpuType::C908
        .profile()
        .implemented
        .contains(IsaExtensions::XTHEAD));
    assert!(RiscvCpuType::C908
        .profile()
        .implemented
        .contains(IsaExtensions::SMEPMP));
    assert!(!RiscvCpuType::C908
        .profile()
        .missing()
        .contains(IsaExtensions::XTHEAD_SYNC));
    // Vector is separate in the c908v profile and not part of c908.
    assert!(!RiscvCpuType::C908
        .profile()
        .declared
        .contains(IsaExtensions::V));

    assert!(RiscvCpuType::C908V.ensure_implemented().is_ok());
    assert!(RiscvCpuType::C908V
        .profile()
        .declared
        .contains(IsaExtensions::V));
    // V is declared by the hardware but only partially implemented: it stays
    // visible in missing()/partial and is not advertised as fully implemented
    // or in dts_isa.
    assert!(RiscvCpuType::C908V
        .profile()
        .missing()
        .contains(IsaExtensions::V));
    assert!(RiscvCpuType::C908V
        .profile()
        .partial
        .contains(IsaExtensions::V));
    assert!(!RiscvCpuType::C908V
        .profile()
        .implemented
        .contains(IsaExtensions::V));
    assert!(RiscvCpuType::C908V.has_vector());
    assert!(!RiscvCpuType::C908.has_vector());
    assert!(RiscvCpuType::C908V
        .profile()
        .dts_isa
        .starts_with("rv64imafdc_"));
}

#[test]
fn c908_v_misa_contains_vector() {
    let misa = RiscvCpuType::C908V.misa();
    assert!(misa & (1 << 21) != 0); // V
    assert_eq!(RiscvCpuType::C908.misa() & (1 << 21), 0);
}

#[test]
fn virt_misa_contains_compressed_and_fp() {
    let misa = RiscvCpuType::Virt.misa();
    assert!(misa & (1 << 0) != 0); // A
    assert!(misa & (1 << 2) != 0); // C
    assert!(misa & (1 << 3) != 0); // D
    assert!(misa & (1 << 5) != 0); // F
    assert!(misa & (1 << 8) != 0); // I
    assert!(misa & (1 << 12) != 0); // M
}

#[test]
fn ima_misa_omits_compressed() {
    let misa = RiscvCpuType::RhetSimRv64Ima.misa();
    assert_eq!(misa & (1 << 2), 0); // C
}

#[test]
fn parse_aliases() {
    for alias in [
        "virt",
        "rhetsim-rv64-advanced",
        "rv64-advanced",
        "advanced",
        "rhetsim-rv64imac",
        "rv64imac",
        "imac",
    ] {
        assert_eq!(
            RiscvCpuType::parse(alias).unwrap(),
            RiscvCpuType::Virt,
            "{alias}"
        );
    }
    for alias in ["u74", "sifive-u74"] {
        assert_eq!(
            RiscvCpuType::parse(alias).unwrap(),
            RiscvCpuType::U74,
            "{alias}"
        );
    }
    for alias in [
        "c908",
        "thead-c908",
        "thead-c908-full",
        "c908-full",
        "xuantie-c908",
    ] {
        assert_eq!(
            RiscvCpuType::parse(alias).unwrap(),
            RiscvCpuType::C908,
            "{alias}"
        );
    }
    for alias in ["c908v", "thead-c908v", "thead-c908-v", "c908-v"] {
        assert_eq!(
            RiscvCpuType::parse(alias).unwrap(),
            RiscvCpuType::C908V,
            "{alias}"
        );
    }
    assert!(RiscvCpuType::parse("rv64gcv").is_err());
}

#[test]
fn profile_descriptors_expose_public_profiles_and_aliases() {
    let descriptors = profile_descriptors();
    assert_eq!(descriptors.len(), RiscvCpuType::ALL.len());
    assert_eq!(descriptors.len(), 4);
    assert!(descriptors
        .iter()
        .all(|desc| !desc.name.contains("ima-only")));
    assert!(!descriptors.iter().any(|desc| desc.name == "rv64ima"));

    for (cpu_type, descriptor) in RiscvCpuType::ALL.iter().zip(descriptors.iter()) {
        assert_eq!(descriptor.name, cpu_type.name());
        assert_eq!(descriptor.aliases, cpu_type.aliases());
        assert!(descriptor.summary.contains(cpu_type.profile().vendor));
        assert!(descriptor.summary.contains(cpu_type.profile().dts_isa));
        for alias in &descriptor.aliases {
            assert_eq!(RiscvCpuType::parse(alias).unwrap(), *cpu_type);
        }
    }
}

#[test]
fn profile_descriptors_are_serializable() {
    let descriptors = profile_descriptors();
    let json = serde_json::to_value(&descriptors).expect("serialize");
    let array = json.as_array().expect("array");
    assert_eq!(array.len(), 4);
    assert_eq!(array[0]["name"], "virt");
    assert_eq!(array[0]["aliases"][0], "rv64imac");
    assert!(array[0]["summary"].as_str().is_some());
}
