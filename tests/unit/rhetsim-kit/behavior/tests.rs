use rhetsim_kit::behavior::*;
use serde_json::json;

#[test]
fn memory_size_reads_standard_keys() {
    assert_eq!(memory_size_from_config(&json!({"size": 4096})), Some(4096));
    assert_eq!(
        memory_size_from_config(&json!({"size_mb": 2})),
        Some(2 * 1024 * 1024)
    );
    assert_eq!(memory_size_from_config(&json!({"other": 1})), None);
    assert_eq!(memory_size_from_config(&json!({})), None);
}

#[test]
fn base_reads_config_or_default() {
    assert_eq!(
        memory_base_from_config(&json!({"base": 0x4000_0000}), 0),
        0x4000_0000
    );
    assert_eq!(
        memory_base_from_config(&json!({}), 0x8000_0000),
        0x8000_0000
    );
}

#[test]
fn catalog_is_the_only_role_source() {
    use rhetsim_kit::catalog::ComponentCatalog;
    use rhetsim_kit::class::{ComponentCategory, ComponentClass, ComponentRole};
    let mut catalog = ComponentCatalog::default();
    let dram = ComponentClass::builder("acme-mem-psram", ComponentCategory::Memory)
        .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
        .roles(&[ComponentRole::Memory, ComponentRole::MainMemory])
        .memory_factory(|_| {
            Err(rhetsim_core::error::RhetError::InvalidConfig(
                "probe".into(),
            ))
        })
        .build()
        .expect("valid class");
    catalog.insert(dram).expect("insert");
    assert!(memory_behavior_of(Some(&catalog), "acme-mem-psram"));
    assert!(class_has_role(
        Some(&catalog),
        "acme-mem-psram",
        ComponentRole::MainMemory
    ));
    assert!(!class_has_role(
        Some(&catalog),
        "acme-mem-psram",
        ComponentRole::Executable
    ));
    // Without a catalog there is no fallback table: nothing resolves.
    assert!(!memory_behavior_of(None, "rhetsim-mem-dram"));
    assert!(!class_has_role(
        None,
        "rhetsim-cpu-riscv",
        ComponentRole::Executable
    ));
    assert!(!class_has_role(None, "acme-unknown", ComponentRole::Memory));
}

#[test]
fn behavior_serializes_as_pure_data() {
    let boot = BootBehavior {
        description: None,
        requirements: BootRequirements {
            assets: vec![AssetRequirement {
                kind: rhetsim_core::boot::AssetKind::new(rhetsim_core::boot::AssetKind::FIRMWARE),
                required: true,
            }],
            services: vec![ServiceRequirement {
                role: rhetsim_kit::class::ComponentRole::TimerSource,
                min: 1,
            }],
        },
    };
    let behavior = ComponentBehavior::new()
        .with_memory(MemoryBehavior {})
        .with_boot(boot);
    let json = serde_json::to_value(behavior).expect("serialize");
    assert_eq!(json["memory"], json!({}));
    assert_eq!(
        json["boot"]["requirements"]["services"][0]["role"],
        json!("timer_source")
    );
    assert_eq!(
        json["boot"]["requirements"]["assets"][0]["kind"],
        json!("firmware")
    );
}

#[test]
fn memory_size_and_validation_cover_all_standard_keys() {
    assert_eq!(
        rhetsim_kit::behavior::memory_size_from_config(&serde_json::json!({"size_kb": 4})),
        Some(4096)
    );
    assert!(rhetsim_kit::behavior::validate_memory_size(0).is_err());
    assert!(rhetsim_kit::behavior::validate_memory_size(
        rhetsim_kit::behavior::MAX_MEMORY_SIZE_BYTES
    )
    .is_ok());
    assert!(rhetsim_kit::behavior::validate_memory_size(
        rhetsim_kit::behavior::MAX_MEMORY_SIZE_BYTES + 1
    )
    .is_err());
}
