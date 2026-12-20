use rhetsim_bus_pci::class::*;
use rhetsim_core::mem::MemTarget;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn routes_ecam_and_mmio_windows() {
    let unit = PciHostUnit::new("pci0", &PciHostConfig::default());
    assert_eq!(unit.base(), DEFAULT_ECAM_BASE);
    assert_eq!(
        unit.size(),
        DEFAULT_MMIO_BASE + DEFAULT_MMIO_SIZE - DEFAULT_ECAM_BASE
    );
    // Offset 0 is the host bridge's ECAM config header (vendor 0x8086).
    let header = unit.read(0, MemAccessSize::U32).expect("ecam read");
    assert_eq!(header & 0xffff, 0x8086);
}

#[test]
fn rejects_overlapping_windows() {
    let class = pci_host_class().expect("PCI host class");
    assert!(class
        .validate_config_value(&serde_json::json!({
            "ecam_base": 0x3000_0000u64,
            "ecam_size": 0x0100_0000u64,
            "mmio_base": 0x3000_1000u64,
            "mmio_size": 0x1000u64,
        }))
        .is_err());
}

#[test]
fn x86_lpc_config_exposes_lpc_pmbase() {
    let unit = PciHostUnit::new(
        "pci0",
        &PciHostConfig {
            x86_lpc: true,
            ..PciHostConfig::default()
        },
    );
    // 00:1f.0 offset 0x40 is the ICH9 PMBASE register OVMF uses to find the
    // ACPI PM timer.
    let lpc = (0x1f << 15) + 0x40;
    let pmbase = unit.read(lpc, MemAccessSize::U32).expect("LPC config read");
    assert_eq!(pmbase & 0xffc0, 0x0600);

    let virt = PciHostUnit::new("pci0", &PciHostConfig::default());
    let absent = virt.read(lpc, MemAccessSize::U32).expect("LPC config read");
    assert_eq!(absent, 0xffff_ffff);
}

#[test]
fn validates_64bit_prefetchable_window() {
    let class = pci_host_class().expect("PCI host class");
    let validate = |config: serde_json::Value| class.validate_config_value(&config);
    assert!(validate(serde_json::json!({
        "mmio64_base": 0x1_0000_0000u64,
    }))
    .is_err());
    assert!(validate(serde_json::json!({
        "mmio64_base": 0x1_0000_0000u64,
        "mmio64_size": 0,
    }))
    .is_err());
    assert!(validate(serde_json::json!({
        "mmio64_base": 0x4000_1000u64,
        "mmio64_size": 0x1000u64,
    }))
    .is_err());
    assert!(validate(serde_json::json!({
        "mmio64_base": 0x1_0000_0000u64,
        "mmio64_size": 0x1000u64,
    }))
    .is_ok());
}
