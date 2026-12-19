use rhetsim_cpu_riscv::profile::*;

#[test]
fn custom_profiles_are_complete() {
    assert!(RiscvCpuType::RhetSimRv64Ima.ensure_implemented().is_ok());
    assert!(RiscvCpuType::RhetSimRv64Imac.ensure_implemented().is_ok());
    assert!(RiscvCpuType::RhetSimRv64Advanced
        .ensure_implemented()
        .is_ok());
}

#[test]
fn advanced_covers_all_standard_extensions() {
    let vendor = IsaExtensions::XTHEAD.union(IsaExtensions::XTHEAD_SYNC);
    let standard = SIFIVE_U74_PROFILE
        .implemented
        .union(THEAD_C908_PROFILE.implemented)
        .union(THEAD_C908_FULL_PROFILE.implemented)
        .difference(vendor);
    let advanced = RiscvCpuType::RhetSimRv64Advanced.profile();
    assert_eq!(advanced.implemented, standard);
    assert!(advanced.implemented.contains(IsaExtensions::F));
    assert!(advanced.implemented.contains(IsaExtensions::D));
    assert!(advanced.implemented.contains(IsaExtensions::SMEPMP));
    assert!(!advanced.implemented.contains(IsaExtensions::XTHEAD));
    assert!(!advanced.implemented.contains(IsaExtensions::XTHEAD_SYNC));
}

#[test]
fn ima_is_a_test_only_fixture() {
    assert!(!RiscvCpuType::ALL.contains(&RiscvCpuType::RhetSimRv64Ima));
    assert!(RiscvCpuType::parse("rv64ima").is_err());
}

#[test]
fn public_profiles_report_missing_features() {
    assert!(RiscvCpuType::SiFiveU74.ensure_implemented().is_ok());
    assert!(RiscvCpuType::SiFiveU74
        .profile()
        .implemented
        .contains(IsaExtensions::F));
    assert!(RiscvCpuType::SiFiveU74
        .profile()
        .implemented
        .contains(IsaExtensions::D));

    assert!(RiscvCpuType::THeadC908.ensure_implemented().is_ok());
    assert!(!RiscvCpuType::THeadC908
        .profile()
        .implemented
        .contains(IsaExtensions::XTHEAD));
    assert!(!RiscvCpuType::THeadC908
        .profile()
        .implemented
        .contains(IsaExtensions::SMEPMP));

    assert!(RiscvCpuType::THeadC908Full.ensure_implemented().is_ok());
    assert!(RiscvCpuType::THeadC908Full
        .profile()
        .implemented
        .contains(IsaExtensions::XTHEAD));
    assert!(RiscvCpuType::THeadC908Full
        .profile()
        .implemented
        .contains(IsaExtensions::SMEPMP));
    assert!(!RiscvCpuType::THeadC908Full
        .profile()
        .missing()
        .contains(IsaExtensions::XTHEAD_SYNC));
    // Vector is optional on C908 and is not part of the base profile.
    assert!(!RiscvCpuType::THeadC908
        .profile()
        .declared
        .contains(IsaExtensions::V));

    assert!(RiscvCpuType::THeadC908V.ensure_implemented().is_ok());
    assert!(RiscvCpuType::THeadC908V
        .profile()
        .declared
        .contains(IsaExtensions::V));
    assert!(RiscvCpuType::THeadC908V.has_vector());
    assert!(!RiscvCpuType::THeadC908Full.has_vector());
    assert!(RiscvCpuType::THeadC908V
        .profile()
        .dts_isa
        .starts_with("rv64imafdcv_"));
}

#[test]
fn c908_v_misa_contains_vector() {
    let misa = RiscvCpuType::THeadC908V.misa();
    assert!(misa & (1 << 21) != 0); // V
    assert_eq!(RiscvCpuType::THeadC908Full.misa() & (1 << 21), 0);
}

#[test]
fn imac_misa_contains_compressed() {
    let misa = RiscvCpuType::RhetSimRv64Imac.misa();
    assert!(misa & (1 << 2) != 0); // C
    assert!(misa & (1 << 8) != 0); // I
    assert!(misa & (1 << 12) != 0); // M
    assert!(misa & (1 << 0) != 0); // A
}

#[test]
fn ima_misa_omits_compressed() {
    let misa = RiscvCpuType::RhetSimRv64Ima.misa();
    assert_eq!(misa & (1 << 2), 0); // C
}

#[test]
fn parse_aliases() {
    assert_eq!(
        RiscvCpuType::parse("rv64imac").unwrap(),
        RiscvCpuType::RhetSimRv64Imac
    );
    assert_eq!(
        RiscvCpuType::parse("rhetsim-rv64-advanced").unwrap(),
        RiscvCpuType::RhetSimRv64Advanced
    );
    assert_eq!(
        RiscvCpuType::parse("advanced").unwrap(),
        RiscvCpuType::RhetSimRv64Advanced
    );
    assert_eq!(
        RiscvCpuType::parse("sifive-u74").unwrap(),
        RiscvCpuType::SiFiveU74
    );
    assert_eq!(
        RiscvCpuType::parse("c908").unwrap(),
        RiscvCpuType::THeadC908
    );
    assert_eq!(
        RiscvCpuType::parse("thead-c908-full").unwrap(),
        RiscvCpuType::THeadC908Full
    );
    assert_eq!(
        RiscvCpuType::parse("c908-v").unwrap(),
        RiscvCpuType::THeadC908V
    );
    assert!(RiscvCpuType::parse("rv64gcv").is_err());
}

#[test]
fn profile_descriptors_expose_public_profiles_and_aliases() {
    let descriptors = profile_descriptors();
    assert_eq!(descriptors.len(), RiscvCpuType::ALL.len());
    assert_eq!(descriptors.len(), 6);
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
    assert_eq!(array.len(), 6);
    assert_eq!(array[0]["name"], "rhetsim-rv64imac");
    assert_eq!(array[0]["aliases"][0], "rv64imac");
    assert!(array[0]["summary"].as_str().is_some());
}
