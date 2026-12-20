use rhetsim_dpu_sapphire::blk::SramVirtioBlk;
use rhetsim_dpu_sapphire::class::*;
use rhetsim_dpu_sapphire::regs::VIRTIO_SRAM_BASE;
use rhetsim_dpu_sapphire::DpuMemory;
use rhetsim_kit::class::CompositeExpandCtx;
use rhetsim_kit::config::ComponentConfig;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::BoundaryKind;
use std::sync::Arc;

#[test]
fn class_declares_factory_child_domain_and_pci_function_port() {
    let class = dpu_class().expect("DPU class");
    assert_eq!(class.kind, KIND);
    assert!(class.caps.contains(UnitCaps::COMPOSITE));
    let composite = class.composite.as_ref().expect("composite descriptor");
    assert_eq!(composite.ports.len(), 1);
    assert_eq!(composite.ports[0].kind, BoundaryKind::PcieFunction);
    assert_eq!(
        composite.ports[0].child_view.as_deref(),
        Some(CHILD_VIEW_ID)
    );
    assert_eq!(composite.ports[0].suffix, PCIE_PORT_SUFFIX);
    assert!(composite.child_domain_factory.is_some());
    let config = serde_json::json!({"host": "cpu0", "virtio_inner": false});
    let child = dpu_child_domain(&CompositeExpandCtx {
        parent_domain: "root",
        unit_id: "dpu",
        kind: KIND,
        config: &config,
    })
    .expect("child domain");
    assert_eq!(
        child["execution"]["local"],
        serde_json::json!("free_running")
    );
    let units = child["units"].as_array().expect("units");
    assert!(units
        .iter()
        .any(|unit| unit["id"] == CHILD_VIEW_ID && unit["kind"] == SOC_KIND));
    assert!(units
        .iter()
        .any(|unit| unit["id"] == "dram0" && unit["kind"] == "rhetsim-mem-dram"));
    assert!(units
        .iter()
        .any(|unit| unit["id"] == "cpu0" && unit["kind"] == "rhetsim-cpu-riscv"));
    assert!(units.iter().any(|unit| unit["id"] == "cpu3"));
    assert!(units.iter().any(|unit| unit["id"] == "clint0"));
    assert!(units.iter().any(|unit| unit["id"] == "plic0"));
    assert!(units.iter().any(|unit| unit["id"] == "uart0"));
    assert!(units
        .iter()
        .any(|unit| unit["id"] == "virtio_sram0" && unit["kind"] == "rhetsim-mem-sram"));
    assert!(units.iter().any(|unit| unit["id"] == "service0"));
    let soc = dpu_soc_class().expect("DPU child class");
    assert_eq!(soc.kind, SOC_KIND);
    assert!(soc.composite.is_none());

    // Child-domain classes declare runtime caps, generic roles and a
    // functional model like every other catalog class.
    let soc = dpu_soc_class().expect("DPU soc class");
    let service = dpu_service_class().expect("DPU service class");
    let doorbell = dpu_doorbell_class().expect("DPU doorbell class");
    let hostwin = dpu_hostwin_class().expect("DPU hostwin class");
    for class in [&soc, &service, &doorbell, &hostwin] {
        assert!(class.behavior.auxiliary, "{}", class.kind);
        assert_eq!(class.models.len(), 1, "{}", class.kind);
        assert_eq!(class.models[0].name, "functional", "{}", class.kind);
        assert_eq!(
            class.models[0].level(),
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
            "{}",
            class.kind
        );
    }
    assert_eq!(soc.caps, UnitCaps::empty());
    assert!(soc.roles.is_empty());
    assert_eq!(service.caps, UnitCaps::empty());
    assert!(service.roles.is_empty());
    assert_eq!(doorbell.caps, UnitCaps::ADDRESSABLE);
    assert_eq!(
        doorbell.roles,
        vec![rhetsim_kit::class::ComponentRole::MmioDevice]
    );
    assert_eq!(hostwin.caps, UnitCaps::ADDRESSABLE);
    assert_eq!(
        hostwin.roles,
        vec![rhetsim_kit::class::ComponentRole::MmioDevice]
    );
}

#[test]
fn config_validation_enforces_endpoint_requirements() {
    let valid = DpuConfig {
        host: "cpu0".to_string(),
        inner_os: None,
        inner_uart_log: None,
        inner_uart_input: None,
        firmware: Some("hetero.bin".to_string()),
        virtio_inner: false,
        virtio_blk: false,
        vdpa: false,
        iommu: None,
        vf_net: None,
    };
    assert!(valid.validate().is_ok());

    let mut missing_iommu = valid.clone();
    missing_iommu.inner_os = Some("os".to_string());
    missing_iommu.vdpa = true;
    let error = missing_iommu.validate().expect_err("vdpa needs iommu");
    assert!(
        error.contains("vdpa requires a virtio-iommu binding"),
        "{error}"
    );

    let mut missing_inner = valid.clone();
    missing_inner.virtio_inner = true;
    let error = missing_inner
        .validate()
        .expect_err("virtio_inner needs inner_os");
    assert!(error.contains("virtio_inner requires inner_os"), "{error}");

    let mut stray_iommu = valid.clone();
    stray_iommu.iommu = Some("virtio-iommu0".to_string());
    let error = stray_iommu.validate().expect_err("iommu needs a backend");
    assert!(error.contains("iommu requires"), "{error}");

    let mut bad_vf = valid;
    bad_vf.vf_net = Some("bogus".to_string());
    let error = bad_vf.validate().expect_err("invalid vf_net");
    assert!(error.contains("invalid vf_net"), "{error}");
}

#[test]
fn sram_virtio_backend_roundtrip() {
    let mem = Arc::new(DpuMemory::local("test-sram", VIRTIO_SRAM_BASE, 4096));
    let blk = SramVirtioBlk::new(mem);
    assert_eq!(blk.sector_capacity(), 8);
}
