//! Aggregate/link anchor for built-in component crates.
//!
//! `linkme` registrations only survive if their component crate is linked into
//! the final binary. The `pub use` lines below are intentional anchors; the
//! CLI depends on this crate and therefore sees every built-in class.

pub use rhetsim_accel_ai2d;
pub use rhetsim_accel_dpu;
pub use rhetsim_accel_gpgpu;
pub use rhetsim_accel_kpu;
pub use rhetsim_accel_npu;
pub use rhetsim_bus_pci;
pub use rhetsim_cpu_arm;
pub use rhetsim_cpu_riscv;
pub use rhetsim_cpu_x86;
pub use rhetsim_intc_clint;
pub use rhetsim_intc_gicv3;
pub use rhetsim_intc_plic;
pub use rhetsim_io_dma;
pub use rhetsim_io_i2c_dw;
pub use rhetsim_io_k230_media;
pub use rhetsim_io_mailbox;
pub use rhetsim_io_rng;
pub use rhetsim_io_sdhci;
pub use rhetsim_io_uart;
pub use rhetsim_kit;
pub use rhetsim_mem_dram;
pub use rhetsim_mem_gddr;
pub use rhetsim_mem_sram;
pub use rhetsim_misc_composite_npu;
pub use rhetsim_misc_hotplug_endpoint;
pub use rhetsim_misc_k230;
pub use rhetsim_misc_sifive_test;
pub use rhetsim_perf_ai2d;
pub use rhetsim_perf_kpu;
pub use rhetsim_virtio;
pub use rhetsim_virtio_blk;
pub use rhetsim_virtio_console;
pub use rhetsim_virtio_net;
pub use rhetsim_virtio_rng;

pub mod boot;
mod pipeline;
pub mod profile;
pub use profile::profile_composers;

use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::class::ComponentError;

/// Build the catalog from all linked component registrations.
///
/// The `pub use` anchors above link each component crate into this binary so
/// its `linkme` `register_component!`/`register_model_provider!` entries
/// survive section garbage collection; no per-crate `register()` function is
/// required.
pub fn builtin_catalog() -> Result<ComponentCatalog, ComponentError> {
    ComponentCatalog::builtin()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpu_endpoint_classes_are_registered() {
        let catalog = builtin_catalog().expect("built-in catalog");
        let dpu = catalog
            .get("rhetsim-accel-dpu")
            .expect("DPU endpoint class");
        assert!(dpu.composite.is_some());
        let soc = catalog
            .get("rhetsim-accel-dpu-soc")
            .expect("DPU child-domain class");
        assert!(soc.composite.is_none());
        for kind in [
            "rhetsim-accel-dpu-service",
            "rhetsim-accel-dpu-doorbell",
            "rhetsim-accel-dpu-hostwin",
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
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::ADDRESSABLE));
        assert!(class
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::TRANSACTIONAL));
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
        assert!(x86
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::EXECUTABLE));
        assert!(x86
            .roles
            .contains(&rhetsim_kit::class::ComponentRole::Executable));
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
        assert!(service
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::IRQ_SINK));
        assert!(service
            .roles
            .contains(&rhetsim_kit::class::ComponentRole::IrqSink));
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
        assert!(x86
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::IRQ_SINK));
    }

    #[test]
    fn riscv_and_arm_cpu_classes_are_registered() {
        let catalog = builtin_catalog().expect("built-in catalog");
        for kind in ["rhetsim-cpu-riscv", "rhetsim-cpu-arm"] {
            let class = catalog
                .get(kind)
                .unwrap_or_else(|| panic!("{kind} CPU class"));
            assert_eq!(class.category, rhetsim_kit::class::ComponentCategory::Cpu);
            assert!(class
                .caps
                .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::EXECUTABLE));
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
        assert!(uart
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::ADDRESSABLE));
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
        assert!(dram
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::ADDRESSABLE));
    }

    #[test]
    fn plic_class_is_registered() {
        let catalog = builtin_catalog().expect("built-in catalog");
        let plic = catalog.get("rhetsim-intc-plic").expect("PLIC class");
        assert!(plic
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::IRQ_SINK));
    }

    #[test]
    fn npu_class_is_registered() {
        let catalog = builtin_catalog().expect("built-in catalog");
        let npu = catalog.get("rhetsim-accel-npu").expect("NPU class");
        assert!(npu
            .caps
            .contains(rhetsim_kit::rhetsim_core::unit::UnitCaps::IRQ_SOURCE));
    }

    fn assert_model_family(kind: &str) {
        let catalog = builtin_catalog().expect("built-in catalog");
        let class = catalog.get(kind).expect("model family class");
        assert_eq!(class.models.len(), class.fidelities.len());
        assert_eq!(class.model_factories.len(), class.fidelities.len() - 1);
        assert!(class
            .model_factories
            .contains_key(&rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel::Loose));
        assert_eq!(
            class.model_name(rhetsim_kit::rhetsim_core::backend::timing::FidelityLevel::Functional),
            Some("functional")
        );
    }

    #[test]
    fn kpu_model_family_is_registered() {
        assert_model_family("rhetsim-accel-kpu");
    }

    #[test]
    fn ai2d_model_family_is_registered() {
        assert_model_family("rhetsim-accel-ai2d");
    }

    #[test]
    fn gpgpu_model_family_is_registered() {
        assert_model_family("rhetsim-accel-gpgpu");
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
}
