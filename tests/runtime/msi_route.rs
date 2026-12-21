//! End-to-end MSI-X routing: manifest IrqDomain -> generic PciHost ->
//! production virtio-pci -> PLIC.
//!
//! The guest-visible MSI-X table is programmed in the virtio BAR; the queue
//! notify triggers a completion, whose MSI-X message is routed through the
//! manifest `(stream, vector) -> INTID + irq_sink` route to PLIC source 5.
//! Function-mask pending/replay is exercised in the same path.

use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::UnitId;
use rhetsim_intc_plic::Plic;
use rhetsim_manifest::{load_document_from_str, ManifestDocument};
use rhetsim_pci::PciHost;
use rhetsim_realizer::{Platform, Realizer};
use std::path::Path;
use std::sync::Arc;

const ECAM_BASE: u64 = 0x3000_0000;
const BAR_BASE: u64 = 0x4000_0000;
const PLIC_BASE: u64 = 0x0c00_0000;
const DRAM_BASE: u64 = 0x8000_0000;

const MANIFEST: &str = r#"
schema_version = 2
name = "msi-route"

[[domains]]
id = "root"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[domains.units.config]
num_sources = 64
num_contexts = 2
base = 0x0c000000

[[domains.units]]
id = "pci0"
kind = "rhetsim-bus-pci"
[domains.units.config]
ecam_base = 0x30000000
ecam_size = 0x01000000
mmio_base = 0x40000000
mmio_size = 0x10000000

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x80000000
size = 0x10000

[[domains.units]]
id = "virtio-blk0"
kind = "rhetsim-io-virtio-blk-pci"
[domains.units.config]
host = "pci0"
backend = "memory"
size = 4096
irq_domain = "intc-remap0"
stream_id = 7

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = ["virtio-blk0"]
targets = [
  { unit = "plic0", base = 0x0c000000, size = 0x04000000 },
  { unit = "dram0", base = 0x80000000, size = 0x10000 },
]

[[domains.buses]]
kind = "irq"
id = "plic-irq"
connections = [
  { from = "virtio-blk0", to = "plic0", port = "irq", irq = 4 },
]

[[domains]]
id = "dev0"
parent = "root"
execution = "passive"

[[domains.buses]]
kind = "mem"
id = "dev-bus"
initiators = []
targets = []

[[boundaries]]
id = "intc-remap0"
kind = "irq_domain"
owner = "platform"

[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0

[[boundaries.sides]]
domain = "dev0"
window_base = 0
window_size = 0

[boundaries.irq_domain]
intid_base = 1
vectors = 8
routes = [
  { stream = 7, vector = 0, intid = 5, irq_sink = "plic0" },
]
"#;

fn realize() -> Platform {
    let loaded = load_document_from_str(MANIFEST).expect("load msi-route manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let catalog = rhetsim_builtin::builtin_catalog().expect("builtin catalog");
    Realizer::with_catalog(Arc::new(catalog))
        .realize_expanded(&expanded, Path::new("."))
        .expect("realize msi-route platform")
}

fn mmio_write(host: &mut PciHost, offset: u64, bytes: &[u8]) {
    assert!(host.mmio_write(BAR_BASE + offset, bytes));
}

fn write_u16(host: &mut PciHost, offset: u64, value: u16) {
    mmio_write(host, offset, &value.to_le_bytes());
}

fn write_u64(host: &mut PciHost, offset: u64, value: u64) {
    mmio_write(host, offset, &value.to_le_bytes());
}

fn descriptor(addr: u64, len: u32, flags: u16, next: u16) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&addr.to_le_bytes());
    bytes[8..12].copy_from_slice(&len.to_le_bytes());
    bytes[12..14].copy_from_slice(&flags.to_le_bytes());
    bytes[14..16].copy_from_slice(&next.to_le_bytes());
    bytes
}

#[test]
fn manifest_irq_domain_routes_virtio_msix_to_plic() {
    let platform = realize();
    let root = platform.root();
    let bus = root.buses.mem_buses.get("sys-bus").expect("sys-bus");
    let plic = root
        .units
        .get(&UnitId::new("plic0"))
        .expect("plic0 unit")
        .lock()
        .expect("plic unit lock")
        .shared::<Plic>()
        .expect("Plic handle");
    let host = rhetsim_pci::find_any_pci_host(&platform.services).expect("generic PciHost");

    // Enable PLIC source 5 on context 0: priority > threshold and enabled.
    bus.write(
        PLIC_BASE + 5 * 4,
        MemAccessSize::U32,
        1,
        0,
        SecurityWorld::Root,
    )
    .expect("plic priority");
    bus.write(
        PLIC_BASE + 0x2000,
        MemAccessSize::U32,
        1 << 5,
        0,
        SecurityWorld::Root,
    )
    .expect("plic enable");
    bus.write(
        PLIC_BASE + 0x20_0000,
        MemAccessSize::U32,
        0,
        0,
        SecurityWorld::Root,
    )
    .expect("plic threshold");

    // Guest virtqueue: one virtio-blk read request (header + data + status).
    let desc_addr = DRAM_BASE + 0x1000;
    let avail_addr = DRAM_BASE + 0x2000;
    let used_addr = DRAM_BASE + 0x3000;
    let header_addr = DRAM_BASE + 0x4000;
    let data_addr = DRAM_BASE + 0x5000;
    let status_addr = DRAM_BASE + 0x6000;
    let mut descriptors = Vec::new();
    descriptors.extend_from_slice(&descriptor(header_addr, 16, 1, 1));
    descriptors.extend_from_slice(&descriptor(data_addr, 512, 2 | 1, 2));
    descriptors.extend_from_slice(&descriptor(status_addr, 1, 2, 0));
    bus.write_bytes(desc_addr, &descriptors, 0, SecurityWorld::Root)
        .expect("descriptors");
    let mut avail = [0u8; 6];
    avail[2..4].copy_from_slice(&1u16.to_le_bytes());
    avail[4..6].copy_from_slice(&0u16.to_le_bytes());
    bus.write_bytes(avail_addr, &avail, 0, SecurityWorld::Root)
        .expect("avail ring");
    bus.write_bytes(header_addr, &[0u8; 16], 0, SecurityWorld::Root)
        .expect("request header");

    let mut host = host.lock().expect("pci host lock");
    let endpoint = ECAM_BASE + (1 << 20);
    let mut id = [0u8; 4];
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x1042_1af4);
    // Enable COMMAND.MEMORY_ENABLE so the BAR is decoded.
    assert!(host.ecam_write(endpoint + 0x04, &2u16.to_le_bytes()));

    // Assign BAR0 and program MSI-X vector 0: addr in the platform MSI
    // window, data = routed INTID 5, unmasked entry.
    assert!(host.ecam_write(endpoint + 0x10, &(BAR_BASE as u32).to_le_bytes()));
    assert!(host.ecam_write(endpoint + 0x14, &0u32.to_le_bytes()));
    let mut entry = [0u8; 16];
    entry[0..8].copy_from_slice(&rhetsim_core::irq::MSI_ADDR_BASE.to_le_bytes());
    entry[8..12].copy_from_slice(&5u32.to_le_bytes());
    mmio_write(&mut host, 0x3000, &entry);

    // Negotiate VIRTIO_F_VERSION_1 and set FEATURES_OK | DRIVER_OK.
    mmio_write(&mut host, 0x08, &0u32.to_le_bytes());
    mmio_write(&mut host, 0x0c, &0u32.to_le_bytes());
    mmio_write(&mut host, 0x08, &1u32.to_le_bytes());
    mmio_write(&mut host, 0x0c, &1u32.to_le_bytes());
    mmio_write(&mut host, 0x14, &[0x0f]);

    // Configure queue 0.
    write_u16(&mut host, 0x16, 0); // queue_select
    write_u16(&mut host, 0x18, 8); // queue_size
    write_u16(&mut host, 0x1a, 0); // queue_msix_vector = 0
    write_u64(&mut host, 0x20, desc_addr);
    write_u64(&mut host, 0x28, avail_addr);
    write_u64(&mut host, 0x30, used_addr);
    mmio_write(&mut host, 0x1c, &[1]); // queue_enable

    // Enable MSI-X with the function mask set: completion must be held in
    // the PBA, not delivered and not routed to INTx.
    assert!(host.ecam_write(endpoint + 0x42, &0xC000u16.to_le_bytes()));
    mmio_write(&mut host, 0x1000, &0u16.to_le_bytes()); // notify queue 0
    assert_eq!(plic.pending_irq(0), None, "function-masked MSI-X held");
    let mut pba = [0u8; 8];
    assert!(host.mmio_read(BAR_BASE + 0x3800, &mut pba));
    assert_eq!(pba[0] & 1, 1, "PBA bit 0 pending");

    // Clearing the function mask replays the pending message through the
    // manifest route into PLIC source 5.
    assert!(host.ecam_write(endpoint + 0x42, &0x8000u16.to_le_bytes()));
    assert_eq!(plic.pending_irq(0), Some(5));
    let claim = bus
        .read(
            PLIC_BASE + 0x20_0004,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root,
        )
        .expect("plic claim");
    assert_eq!(claim, 5);
    bus.write(
        PLIC_BASE + 0x20_0004,
        MemAccessSize::U32,
        5,
        0,
        SecurityWorld::Root,
    )
    .expect("plic complete");
    assert_eq!(
        plic.pending_irq(0),
        None,
        "edge pulse self-clears after claim"
    );
}
