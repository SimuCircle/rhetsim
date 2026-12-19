use rhetsim_cpu_arm::profile::{lookup, profile_descriptors, ArmProfileFamily};

#[test]
fn reserved_families_report_no_profiles() {
    for family in [ArmProfileFamily::Arm, ArmProfileFamily::Aarch64] {
        let error = lookup(family, "cortex-a53").expect_err("reserved");
        assert!(error.contains("no "), "{error}");
        assert!(error.contains(family.name()), "{error}");
        assert!(error.contains("cortex-a53"), "{error}");
    }
    assert_eq!(ArmProfileFamily::Arm.name(), "ARM");
    assert_eq!(ArmProfileFamily::Aarch64.name(), "AArch64");
}

#[test]
fn no_profile_descriptors_are_registered_yet() {
    assert!(profile_descriptors().is_empty());
    let class = rhetsim_cpu_arm::arm_cpu_class().expect("arm class");
    assert!(class.profiles.is_empty());
}
