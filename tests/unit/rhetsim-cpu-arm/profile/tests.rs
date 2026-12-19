use rhetsim_cpu_arm::profile::{lookup, profile_descriptors, ArmCpuType, ArmProfileFamily};

#[test]
fn aarch64_profiles_are_registered() {
    assert_eq!(
        lookup(ArmProfileFamily::Aarch64, "rhetsim-aarch64").expect("default profile"),
        "rhetsim-aarch64"
    );
    assert_eq!(
        lookup(ArmProfileFamily::Aarch64, "cortex-a53").expect("A53 profile"),
        "cortex-a53"
    );
    assert_eq!(
        lookup(ArmProfileFamily::Aarch64, "a72").expect("A72 alias"),
        "cortex-a72"
    );
    assert_eq!(ArmCpuType::default(), ArmCpuType::RhetSimAarch64);
    assert_eq!(ArmCpuType::default().compatible(), "arm,cortex-a53");
    let error = lookup(ArmProfileFamily::Aarch64, "unknown-model").expect_err("unknown");
    assert!(error.contains("unknown-model"), "{error}");
    assert_eq!(ArmProfileFamily::Arm.name(), "ARM");
    assert_eq!(ArmProfileFamily::Aarch64.name(), "AArch64");
}

#[test]
fn arm_family_still_reports_no_profiles() {
    let error = lookup(ArmProfileFamily::Arm, "cortex-a53").expect_err("reserved");
    assert!(error.contains("no ARM"), "{error}");
    assert!(error.contains("cortex-a53"), "{error}");
}

#[test]
fn profile_descriptors_are_exposed_by_the_class() {
    let descriptors = profile_descriptors();
    assert_eq!(descriptors.len(), 4);
    assert!(descriptors
        .iter()
        .any(|descriptor| descriptor.name == "rhetsim-aarch64"));
    let class = rhetsim_cpu_arm::arm_cpu_class().expect("arm class");
    assert_eq!(class.profiles.len(), 4);
}
