use rhetsim_cpu_x86::*;

#[test]
fn kvm_model_is_not_deterministic() {
    let class = x86_class().expect("x86 class");
    let model = class
        .model_for(rhetsim_kit::backend::timing::FidelityLevel::Functional)
        .expect("x86 model");
    assert!(!model.guarantees.deterministic);
    assert!(model.guarantees.io_contract);
}

#[test]
fn rejects_legacy_x86_boot_fields_in_unit_config() {
    let class = x86_class().expect("x86 class");
    for key in ["memory_size", "payload", "console"] {
        let mut config = serde_json::json!({ "harts": 1 });
        config[key] = serde_json::json!(1);
        let error = class
            .validate_config_value(&config)
            .expect_err("legacy boot key");
        assert!(error.contains(&format!("config.{key}")), "{error}");
        assert!(error.contains("declare x86 boot assets"), "{error}");
    }
}

#[test]
fn rejects_legacy_x86_device_fields_in_unit_config() {
    let class = x86_class().expect("x86 class");
    for key in [
        "virtio_blk",
        "virtio_console",
        "virtio_net",
        "net_backend",
        "virtio_iommu",
        "riscv_soc",
    ] {
        let mut config = serde_json::json!({ "harts": 1 });
        config[key] = serde_json::json!(1);
        let error = class
            .validate_config_value(&config)
            .expect_err("legacy device key");
        assert!(error.contains(&format!("config.{key}")), "{error}");
    }
}

#[test]
fn accepts_generic_x86_cpu_config() {
    let class = x86_class().expect("x86 class");
    assert!(class
        .validate_config_value(&serde_json::json!({ "harts": 2 }))
        .is_ok());
    assert!(class
        .validate_config_value(&serde_json::Value::Null)
        .is_ok());
    let error = class
        .validate_config_value(&serde_json::json!({ "harts": 0 }))
        .expect_err("zero harts");
    assert!(error.contains("harts"), "{error}");
    assert!(class.profiles.is_empty());
}
