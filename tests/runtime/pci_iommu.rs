//! End-to-end generic PciHost + virtio-iommu wiring: author manifest
//! expansion synthesizes the TranslationDomain boundary and DMA port; the
//! generic PCI host realizes both the virtio-iommu and a dependent virtio
//! device, and that device's DMA port translates IOVAs through the boundary.

use rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_core::iommu::{DomainId, IommuPerms};
use rhetsim_core::mem::GuestMem;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::service::{TranslationDomainService, TRANSLATION_DOMAIN_SERVICE_KEY};
use rhetsim_manifest::load_from_str;
use rhetsim_pci::PciHost;
use rhetsim_realizer::Realizer;
use rhetsim_virtio_api::viot_endpoint;
use std::sync::Arc;

const ECAM_BASE: u64 = 0x3000_0000;

const MANIFEST: &str = r#"
name = "generic-pci-iommu"

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[units.config]
num_sources = 64
num_contexts = 2
base = 0x0c000000

[[units]]
id = "pci0"
kind = "rhetsim-bus-pci"
[units.config]
ecam_base = 0x30000000
ecam_size = 0x01000000
mmio_base = 0x40000000
mmio_size = 0x10000000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size = 0x10000

[[units]]
id = "virtio-iommu0"
kind = "rhetsim-io-virtio-iommu-pci"
[units.config]
host = "pci0"

[[units]]
id = "virtio-rng0"
kind = "rhetsim-io-virtio-rng-pci"
[units.config]
host = "pci0"
iommu = "virtio-iommu0"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["virtio-rng0", "virtio-iommu0"]

[[buses.targets]]
unit = "plic0"
base = 0x0c000000
size = 0x04000000

[[buses.targets]]
unit = "dram0"
base = 0x80000000
size = 0x10000

[[buses]]
kind = "irq"
id = "plic-irq"
[[buses.connections]]
from = "virtio-iommu0"
to = "plic0"
port = "irq"
irq = 4
[[buses.connections]]
from = "virtio-rng0"
to = "plic0"
port = "irq"
irq = 5
"#;

fn pci_devices(host: &mut PciHost) -> Vec<(u64, u32)> {
    let mut devices = Vec::new();
    for bus in 1..=8u64 {
        let mut raw = [0u8; 4];
        if host.ecam_read(ECAM_BASE + (bus << 20), &mut raw) {
            let id = u32::from_le_bytes(raw);
            if id != 0xffff_ffff {
                devices.push((bus, id));
            }
        }
    }
    devices.sort_unstable_by_key(|(_, id)| *id);
    devices
}

#[test]
fn generic_pci_host_realizes_virtio_iommu_and_translated_dma_port() {
    let manifest = load_from_str(MANIFEST).expect("parse manifest");
    let catalog = rhetsim_builtin::builtin_catalog().expect("builtin catalog");
    let mut platform = Realizer::with_catalog(Arc::new(catalog))
        .realize(&manifest)
        .expect("realize generic pci+iommu platform");

    let host = rhetsim_pci::find_any_pci_host(&platform.services).expect("generic PciHost");
    let mut host = host.lock().expect("pci host lock");
    let devices = pci_devices(&mut host);
    // virtio-rng type 4 (0x1044) and virtio-iommu type 23 (0x1057).
    let ids: Vec<u32> = devices.iter().map(|(_, id)| *id).collect();
    assert_eq!(ids, vec![0x1044_1af4, 0x1057_1af4], "PCI ids {ids:#x?}");
    let rng_bus = devices
        .iter()
        .find(|(_, id)| *id == 0x1044_1af4)
        .map(|(bus, _)| *bus)
        .expect("virtio-rng bus");
    let iommu_bus = devices
        .iter()
        .find(|(_, id)| *id == 0x1057_1af4)
        .map(|(bus, _)| *bus)
        .expect("virtio-iommu bus");
    assert!(
        rng_bus > iommu_bus,
        "dependent device is allocated after the iommu"
    );
    let expected_stream = viot_endpoint((rng_bus as u8, 0, 0), iommu_bus as u8 + 1);

    let port = platform
        .dma_ports
        .get("virtio-rng0.dma")
        .expect("synthesized DMA port");
    assert!(port.has_target(), "DMA port target bus bound");
    assert!(port.translation().is_some(), "DMA port translates");
    assert_eq!(
        port.stream(),
        expected_stream,
        "generic realize binds the VIOT endpoint id to the DMA port stream"
    );

    // Program the generated TranslationDomain boundary: attach the VIOT
    // endpoint id derived from the guest-visible PCI topology and map an IOVA
    // window onto DRAM.
    let service = platform
        .services
        .get_typed::<TranslationDomainService>(TRANSLATION_DOMAIN_SERVICE_KEY)
        .expect("translation domain service");
    let program = service
        .0
        .translation_domain("virtio-iommu0")
        .expect("virtio-iommu boundary");
    let stream = expected_stream;
    // Before the guest attaches the endpoint, DMA fails closed.
    let probe = DmaPortGuestMem::new(
        Arc::clone(&platform.dma_ports) as _,
        "virtio-rng0.dma",
        SecurityWorld::Normal,
    );
    assert!(probe.read_guest(0x1000, 4).is_err());
    program
        .attach(stream, DomainId(1))
        .expect("attach stream to domain");
    program
        .map(DomainId(1), 0x1000, 0x2000, 0x8000_0000, IommuPerms::rw())
        .expect("map IOVA window");

    let memory = DmaPortGuestMem::new(
        Arc::clone(&platform.dma_ports) as _,
        "virtio-rng0.dma",
        SecurityWorld::Normal,
    );
    memory
        .write_guest(0x1010, &[1, 2, 3, 4])
        .expect("translated DMA write");
    assert_eq!(
        memory.read_guest(0x1010, 4).expect("translated DMA read"),
        vec![1, 2, 3, 4]
    );
    let dram = platform.host_memory("dram0").expect("dram0 host memory");
    let mut bytes = [0u8; 4];
    dram.read_bytes(0x10, &mut bytes).expect("read backing");
    assert_eq!(bytes, [1, 2, 3, 4]);

    // Unmapped IOVA fails closed instead of falling back to identity.
    assert!(memory.read_guest(0x2000, 4).is_err());
    // The mappings live in the boundary state, so resetting the boundary
    // revokes them.
    assert!(platform.boundary("virtio-iommu0").is_some());
    platform.reset_boundaries().expect("reset boundaries");
    assert!(memory.read_guest(0x1010, 4).is_err());
}

const LATE_MANIFEST: &str = r#"
name = "late-generic-pci-iommu"

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[units.config]
num_sources = 64
num_contexts = 2
base = 0x0c000000

[[units]]
id = "pci0"
kind = "rhetsim-bus-pci"
[units.config]
ecam_base = 0x30000000
ecam_size = 0x01000000
mmio_base = 0x40000000
mmio_size = 0x10000000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size = 0x10000

[[units]]
id = "virtio-rng0"
kind = "rhetsim-io-virtio-rng-pci"
[units.config]
host = "pci0"
iommu = "virtio-iommu0"

[[units]]
id = "virtio-iommu0"
kind = "rhetsim-io-virtio-iommu-pci"
[units.config]
host = "pci0"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["virtio-rng0", "virtio-iommu0"]

[[buses.targets]]
unit = "plic0"
base = 0x0c000000
size = 0x04000000

[[buses.targets]]
unit = "dram0"
base = 0x80000000
size = 0x10000

[[buses]]
kind = "irq"
id = "plic-irq"
[[buses.connections]]
from = "virtio-iommu0"
to = "plic0"
port = "irq"
irq = 4
[[buses.connections]]
from = "virtio-rng0"
to = "plic0"
port = "irq"
irq = 5
"#;

#[test]
fn generic_pci_host_requires_iommu_realized_before_dependent_device() {
    let manifest = load_from_str(LATE_MANIFEST).expect("parse manifest");
    let catalog = rhetsim_builtin::builtin_catalog().expect("builtin catalog");
    let result = Realizer::with_catalog(Arc::new(catalog)).realize(&manifest);
    let error = match result {
        Ok(_) => panic!("dependent device realized before its virtio-iommu"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("virtio-iommu0") && error.contains("declare"),
        "unexpected error: {error}"
    );
}
