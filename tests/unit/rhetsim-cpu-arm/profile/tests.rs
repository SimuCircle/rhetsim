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

#[test]
fn custom_profile_table_drives_class_validation() {
    use rhetsim_cpu_arm::arm_cpu_class_with_profiles;
    use rhetsim_cpu_arm::config::ArmCpuConfig;
    use rhetsim_cpu_arm::profile::{ArmCpuProfile, ArmProfileTable};

    let mut profiles = ArmProfileTable::builtin();
    profiles.push(
        ArmCpuProfile::new("cortex-test", "arm,cortex-test", ArmCpuType::CortexA53)
            .with_aliases(&["a-test"])
            .with_summary("synthetic ARM profile"),
    );
    let class = arm_cpu_class_with_profiles(profiles.clone()).expect("class");
    assert!(class
        .profiles
        .iter()
        .any(|descriptor| descriptor.name == "cortex-test"));
    assert!(class
        .validate_config_value(&serde_json::json!({"cpu": "cortex-test"}))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"cpu": "unknown-profile"}))
        .is_err());
    let config =
        ArmCpuConfig::from_json_with_profiles(&serde_json::json!({"cpu": "a-test"}), &profiles)
            .expect("config resolves alias from table");
    assert_eq!(
        config
            .resolved_compatible_from(&profiles)
            .expect("compatible"),
        "arm,cortex-test"
    );
}
