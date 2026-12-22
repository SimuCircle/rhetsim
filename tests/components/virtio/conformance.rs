//! CK conformance suites for virtio device classes.

use rhetsim_bus_pci::pci_host_class;
use rhetsim_component_conformance::{Conformance, TestPlatform};
use rhetsim_kit::prelude::MemAccessSize;
// Link the virtio transport registrar so its distributed-slice provider is
// present in this test binary.
use rhetsim_virtio as _;
use rhetsim_virtio_blk::{virtio_blk_class, virtio_blk_pci_class};
use rhetsim_virtio_console::virtio_console_pci_class;
use rhetsim_virtio_net::{virtio_net_class, virtio_net_pci_class};
use rhetsim_virtio_rng::virtio_rng_pci_class;

fn virtio_mmio_identity(platform: &TestPlatform, expected_device_id: u64) -> Result<(), String> {
    let magic = platform
        .mmio_read(0x000, MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if magic != 0x7472_6976 {
        return Err(format!("virtual magic read back {magic:#x}"));
    }
    let version = platform
        .mmio_read(0x004, MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if version != 2 {
        return Err(format!("virtio-mmio version read back {version}"));
    }
    let device_id = platform
        .mmio_read(0x008, MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if device_id != expected_device_id {
        return Err(format!(
            "virtio-mmio device id read back {device_id}, expected {expected_device_id}"
        ));
    }
    Ok(())
}

#[test]
fn virtio_blk_conformance() {
    Conformance::new(virtio_blk_class().expect("virtio-blk class"))
        .config(serde_json::json!({"backend": "memory", "size": 4096}))
        .case("mmio_identity", |platform| {
            virtio_mmio_identity(platform, 2)
        })
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn virtio_net_conformance() {
    Conformance::new(virtio_net_class().expect("virtio-net class"))
        .config(serde_json::json!({"backend": "null"}))
        .case("mmio_identity", |platform| {
            virtio_mmio_identity(platform, 1)
        })
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn virtio_blk_pci_conformance() {
    Conformance::new(virtio_blk_pci_class().expect("virtio-blk PCI class"))
        .config(serde_json::json!({
            "host": "pci0",
            "backend": "memory",
            "size": 4096
        }))
        .companion(
            "pci0",
            pci_host_class().expect("PCI host class"),
            serde_json::json!({}),
        )
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn virtio_net_pci_conformance() {
    Conformance::new(virtio_net_pci_class().expect("virtio-net PCI class"))
        .config(serde_json::json!({"host": "pci0", "backend": "null"}))
        .companion(
            "pci0",
            pci_host_class().expect("PCI host class"),
            serde_json::json!({}),
        )
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn virtio_rng_pci_conformance() {
    Conformance::new(virtio_rng_pci_class().expect("virtio-rng PCI class"))
        .config(serde_json::json!({"host": "pci0"}))
        .companion(
            "pci0",
            pci_host_class().expect("PCI host class"),
            serde_json::json!({}),
        )
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn virtio_console_pci_conformance() {
    Conformance::new(virtio_console_pci_class().expect("virtio-console PCI class"))
        .config(serde_json::json!({"host": "pci0"}))
        .companion(
            "pci0",
            pci_host_class().expect("PCI host class"),
            serde_json::json!({}),
        )
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn virtio_iommu_pci_conformance() {
    Conformance::new(rhetsim_virtio::iommu::virtio_iommu_class().expect("virtio-iommu PCI class"))
        .config(serde_json::json!({"host": "pci0"}))
        .companion(
            "pci0",
            pci_host_class().expect("PCI host class"),
            serde_json::json!({}),
        )
        .run_with_evidence()
        .assert_ok();
}
