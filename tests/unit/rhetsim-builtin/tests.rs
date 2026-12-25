use rhetsim_builtin::*;

#[test]
fn dpu_endpoint_classes_are_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let dpu = catalog
        .get("rhetsim-dpu-sapphire")
        .expect("DPU endpoint class");
    assert!(dpu.composite.is_some());
    let soc = catalog
        .get("rhetsim-dpu-sapphire-soc")
        .expect("DPU child-domain class");
    assert!(soc.composite.is_none());
    for kind in [
        "rhetsim-dpu-sapphire-service",
        "rhetsim-dpu-sapphire-doorbell",
        "rhetsim-dpu-sapphire-hostwin",
    ] {
        assert!(
            catalog.get(kind).is_some(),
            "missing DPU child class {kind}"
        );
    }
}

#[test]
fn io_dma_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let class = catalog.get("rhetsim-io-dma").expect("DMA engine class");
    assert!(class
        .caps
        .contains(rhetsim_kit::unit::UnitCaps::ADDRESSABLE));
    assert!(class
        .caps
        .contains(rhetsim_kit::unit::UnitCaps::TRANSACTIONAL));
}

#[test]
fn every_builtin_class_meets_model_evidence_contract() {
    let catalog = builtin_catalog().expect("built-in catalog");
    for kind in catalog.known_kinds() {
        let class = catalog.get(kind).expect("class for known kind");
        rhetsim_kit::conformance::check_models(class)
            .unwrap_or_else(|error| panic!("class '{kind}' fails model evidence: {error}"));
    }
}

#[test]
fn production_catalog_excludes_test_fixtures() {
    let catalog = builtin_catalog().expect("built-in catalog");
    assert!(catalog.get("rhetsim-cpu-mock").is_none());
    assert!(catalog.get("rhetsim-misc-hotplug-virtio-pci").is_none());
    assert!(catalog.get("rhetsim-cpu-riscv").is_some());
}

#[test]
fn x86_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let x86 = catalog.get("rhetsim-cpu-x86").expect("x86 CPU class");
    assert!(x86.caps.contains(rhetsim_kit::unit::UnitCaps::EXECUTABLE));
    assert!(x86
        .roles
        .contains(&rhetsim_kit::class::ComponentRole::Executable));
}

const X86_DEVICE_CLASSES: &[&str] = &[
    "rhetsim-x86-com1",
    "rhetsim-x86-cmos",
    "rhetsim-x86-pm-timer",
    "rhetsim-x86-smi",
    "rhetsim-x86-s5",
    "rhetsim-x86-reset",
    "rhetsim-x86-fw-cfg",
    "rhetsim-x86-kvm-service",
];

#[test]
fn x86_device_classes_follow_host_arch() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let present = X86_DEVICE_CLASSES
        .iter()
        .filter(|kind| catalog.get(kind).is_some())
        .count();
    if cfg!(target_arch = "x86_64") {
        assert_eq!(
            present,
            X86_DEVICE_CLASSES.len(),
            "x86 device classes must be registered on x86_64"
        );
    } else {
        assert_eq!(
            present, 0,
            "x86 device classes are target-gated to x86_64 hosts"
        );
        let x86 = catalog.get("rhetsim-cpu-x86").expect("x86 CPU class");
        assert!(x86.caps.contains(rhetsim_kit::unit::UnitCaps::EXECUTABLE));
        assert!(x86.caps.contains(rhetsim_kit::unit::UnitCaps::IRQ_SINK));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_machine_device_classes_are_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    for kind in [
        "rhetsim-x86-com1",
        "rhetsim-x86-cmos",
        "rhetsim-x86-pm-timer",
        "rhetsim-x86-smi",
        "rhetsim-x86-s5",
        "rhetsim-x86-reset",
        "rhetsim-x86-fw-cfg",
        "rhetsim-x86-kvm-service",
        "rhetsim-bus-pci",
    ] {
        assert!(catalog.get(kind).is_some(), "missing class {kind}");
    }
    let service = catalog
        .get("rhetsim-x86-kvm-service")
        .expect("KVM service class");
    assert!(service.caps.contains(rhetsim_kit::unit::UnitCaps::IRQ_SINK));
    assert!(service
        .roles
        .contains(&rhetsim_kit::class::ComponentRole::IrqSink));
    let com1 = catalog.get("rhetsim-x86-com1").expect("COM1 class");
    assert!(com1
        .roles
        .contains(&rhetsim_kit::class::ComponentRole::Console));
    for kind in ["rhetsim-x86-s5", "rhetsim-x86-reset"] {
        let class = catalog
            .get(kind)
            .unwrap_or_else(|| panic!("missing {kind}"));
        assert!(
            class
                .roles
                .contains(&rhetsim_kit::class::ComponentRole::ShutdownSink),
            "{kind} must declare ShutdownSink"
        );
    }
}

#[test]
fn virtio_pci_device_classes_are_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    for kind in [
        "rhetsim-io-virtio-blk-pci",
        "rhetsim-io-virtio-net-pci",
        "rhetsim-io-virtio-console-pci",
        "rhetsim-io-virtio-rng-pci",
        "rhetsim-io-virtio-iommu-pci",
    ] {
        assert!(catalog.get(kind).is_some(), "missing class {kind}");
    }
    let x86 = catalog.get("rhetsim-cpu-x86").expect("x86 CPU class");
    assert!(x86.caps.contains(rhetsim_kit::unit::UnitCaps::IRQ_SINK));
}

#[test]
fn riscv_and_arm_cpu_classes_are_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    for kind in ["rhetsim-cpu-riscv", "rhetsim-cpu-arm"] {
        let class = catalog
            .get(kind)
            .unwrap_or_else(|| panic!("{kind} CPU class"));
        assert_eq!(class.category, rhetsim_kit::class::ComponentCategory::Cpu);
        assert!(class.caps.contains(rhetsim_kit::unit::UnitCaps::EXECUTABLE));
        assert!(class
            .roles
            .contains(&rhetsim_kit::class::ComponentRole::Executable));
    }
    let riscv = catalog.get("rhetsim-cpu-riscv").expect("RISC-V CPU class");
    let arm = catalog.get("rhetsim-cpu-arm").expect("ARM CPU class");
    assert_eq!(riscv.kind, "rhetsim-cpu-riscv");
    assert_eq!(arm.kind, "rhetsim-cpu-arm");
}

#[test]
fn uart_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let uart = catalog.get("rhetsim-io-uart").expect("UART class");
    assert_eq!(uart.kind, "rhetsim-io-uart");
    assert!(uart.caps.contains(rhetsim_kit::unit::UnitCaps::ADDRESSABLE));
    assert!(uart
        .roles
        .contains(&rhetsim_kit::class::ComponentRole::Console));
    let finisher = catalog
        .get("rhetsim-misc-sifive-test")
        .expect("SiFive test class");
    assert!(finisher
        .roles
        .contains(&rhetsim_kit::class::ComponentRole::ShutdownSink));
}

#[test]
fn composite_npu_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let composite = catalog
        .get("rhetsim-misc-composite-npu")
        .expect("composite class");
    assert!(composite.composite.is_some());
    assert!(catalog.get("rhetsim-mem-sram").is_some());
}

#[test]
fn dram_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let dram = catalog.get("rhetsim-mem-dram").expect("DRAM class");
    assert!(dram.caps.contains(rhetsim_kit::unit::UnitCaps::ADDRESSABLE));
}

#[test]
fn plic_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let plic = catalog.get("rhetsim-intc-plic").expect("PLIC class");
    assert!(plic.caps.contains(rhetsim_kit::unit::UnitCaps::IRQ_SINK));
}

#[test]
fn npu_class_is_registered() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let npu = catalog.get("rhetsim-npu-selfdef").expect("NPU class");
    assert!(npu.caps.contains(rhetsim_kit::unit::UnitCaps::IRQ_SOURCE));
}

fn assert_model_family(kind: &str) {
    let catalog = builtin_catalog().expect("built-in catalog");
    let class = catalog.get(kind).expect("model family class");
    assert_eq!(class.models.len(), class.fidelities.len());
    assert_eq!(class.model_factories.len(), class.fidelities.len() - 1);
    assert!(class
        .model_factories
        .contains_key(&rhetsim_kit::backend::timing::FidelityLevel::Loose));
    assert_eq!(
        class.model_name(rhetsim_kit::backend::timing::FidelityLevel::Functional),
        Some("functional")
    );
}

#[test]
fn kpu_model_family_is_registered() {
    assert_model_family("rhetsim-kpu-k230");
}

#[test]
fn ai2d_model_family_is_registered() {
    assert_model_family("rhetsim-k230-ai2d");
}

#[test]
fn gpgpu_model_family_is_registered() {
    assert_model_family("rhetsim-gpgpu-sagora");
}
#[test]
fn component_registrations_are_linked_exactly_once() {
    let mut class_kinds = std::collections::BTreeSet::new();
    for factory in rhetsim_kit::catalog::COMPONENT_CLASSES.iter() {
        let class = factory().expect("component class factory");
        assert!(
            class_kinds.insert(class.kind.clone()),
            "component kind '{}' registered more than once",
            class.kind
        );
    }
    let catalog = builtin_catalog().expect("built-in catalog");
    assert_eq!(catalog.known_kinds().len(), class_kinds.len());

    let mut provider_counts: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for factory in rhetsim_kit::catalog::MODEL_PROVIDERS.iter() {
        let provider = factory().expect("model provider factory");
        assert!(!provider.entries.is_empty(), "empty model provider");
        *provider_counts.entry(provider.kind).or_insert(0) += 1;
        assert!(
            class_kinds.contains(provider.kind),
            "model provider references unregistered kind '{}'",
            provider.kind
        );
    }
    for (kind, count) in provider_counts {
        assert_eq!(
            count, 1,
            "model provider for kind '{kind}' registered {count} times"
        );
    }
}

#[test]
fn schema_derived_classes_match_declared_caps() {
    let catalog = builtin_catalog().expect("built-in catalog");
    let mut derived = 0usize;
    for kind in catalog.known_kinds() {
        let class = catalog.get(kind).expect("class for known kind");
        if let Some(declared) = class.schema_declared_caps() {
            assert_eq!(
                class.caps, declared,
                "class '{kind}' caps differ from its UnitCapsSchema"
            );
            derived += 1;
        }
    }
    assert!(
        derived > 0,
        "built-in catalog should contain schema-derived classes"
    );
}
